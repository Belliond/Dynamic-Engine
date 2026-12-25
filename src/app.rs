//! Shared application state. Lives on the main thread's event loop, but the tray
//! thread and the OLE drop target also mutate it, so everything is behind mutexes.

use crate::config::{Fit, Settings};
use crate::wallpaper::{EngineCommand, EngineHandle};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppEvent {
    ShowLibrary,
    Quit,
}

pub fn display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or(path)
        .to_string()
}

#[derive(Default)]
pub struct Shelf {
    pub paths: Vec<String>,
    pub last_activity: Option<Instant>,
}

impl Shelf {
    /// Adds paths (case-insensitive dedupe). Returns how many were newly added.
    pub fn add(&mut self, paths: impl IntoIterator<Item = String>) -> usize {
        let mut added = 0;
        for p in paths {
            if p.is_empty() || self.paths.iter().any(|q| q.eq_ignore_ascii_case(&p)) {
                continue;
            }
            self.paths.push(p);
            added += 1;
        }
        if added > 0 {
            self.last_activity = Some(Instant::now());
        }
        added
    }

    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.paths.len() {
            return false;
        }
        self.paths.remove(index);
        self.last_activity = Some(Instant::now());
        true
    }

    pub fn clear(&mut self) {
        self.paths.clear();
        self.last_activity = None;
    }

    pub fn touch(&mut self) {
        if !self.paths.is_empty() {
            self.last_activity = Some(Instant::now());
        }
    }

    pub fn expired(&self, now: Instant, timeout: Duration) -> bool {
        !self.paths.is_empty()
            && !timeout.is_zero()
            && self
                .last_activity
                .is_some_and(|t| now.saturating_duration_since(t) >= timeout)
    }
}

pub struct AppCore {
    pub settings: Mutex<Settings>,
    pub engine: EngineHandle,
    pub shelf: Mutex<Shelf>,
}

impl AppCore {
    pub fn new(settings: Settings, engine: EngineHandle) -> Arc<Self> {
        Arc::new(Self {
            settings: Mutex::new(settings),
            engine,
            shelf: Mutex::new(Shelf::default()),
        })
    }

    fn save_locked(settings: &Settings) {
        if let Err(e) = settings.save() {
            eprintln!("Dynamic Engine: failed to save settings: {e}");
        }
    }

    pub fn add_wallpaper(&self, path: String) {
        let mut s = self.settings.lock().unwrap();
        s.add_wallpaper(&path);
        Self::save_locked(&s);
        let _ = self.engine.tx.send(EngineCommand::SetWallpaper(Some(path)));
    }

    pub fn select_wallpaper(&self, path: &str) {
        let mut s = self.settings.lock().unwrap();
        let Some(stored) = s.library.iter().find(|p| p.eq_ignore_ascii_case(path)).cloned() else {
            return;
        };
        s.active = Some(stored.clone());
        Self::save_locked(&s);
        let _ = self.engine.tx.send(EngineCommand::SetWallpaper(Some(stored)));
    }

    pub fn remove_wallpaper(&self, path: &str) {
        let mut s = self.settings.lock().unwrap();
        let before = s.active.clone();
        s.remove_wallpaper(path);
        if before != s.active {
            let _ = self.engine.tx.send(EngineCommand::SetWallpaper(s.active.clone()));
        }
        Self::save_locked(&s);
    }

    pub fn set_fit(&self, fit: Fit) {
        let mut s = self.settings.lock().unwrap();
        s.fit = fit;
        Self::save_locked(&s);
        let _ = self.engine.tx.send(EngineCommand::SetFit(fit));
    }

    pub fn set_paused(&self, paused: bool) {
        let mut s = self.settings.lock().unwrap();
        s.paused = paused;
        Self::save_locked(&s);
        let _ = self.engine.tx.send(EngineCommand::SetPaused(paused));
    }

    pub fn set_island_enabled(&self, enabled: bool) {
        let mut s = self.settings.lock().unwrap();
        s.island_enabled = enabled;
        Self::save_locked(&s);
    }

    pub fn set_taskbar_mode(&self, mode: crate::config::TaskbarMode) {
        let mut s = self.settings.lock().unwrap();
        if mode == crate::config::TaskbarMode::Off {
            s.set_module_taskbar(false);
        } else {
            s.taskbar = mode;
            s.module_taskbar = true;
        }
        Self::save_locked(&s);
        crate::taskbar::apply(crate::taskbar::Appearance::from_settings(&s));
    }

    pub fn set_clock_enabled(&self, enabled: bool) {
        let mut s = self.settings.lock().unwrap();
        s.clock_enabled = enabled;
        Self::save_locked(&s);
    }

    pub fn set_clock_position(&self, x: i32, y: i32) {
        let mut s = self.settings.lock().unwrap();
        s.clock_x = x;
        s.clock_y = y;
        Self::save_locked(&s);
    }

    pub fn set_clock_scale(&self, value: i32) {
        let mut s = self.settings.lock().unwrap();
        s.clock_scale = value.clamp(crate::config::CLOCK_SCALE_MIN, crate::config::CLOCK_SCALE_MAX);
        Self::save_locked(&s);
    }

    pub fn set_clock_24h(&self, enabled: bool) {
        let mut s = self.settings.lock().unwrap();
        s.clock_24h = enabled;
        Self::save_locked(&s);
    }

    pub fn set_clock_date_format(&self, index: usize) {
        let Some(format) = crate::config::CLOCK_DATE_FORMATS.get(index) else {
            return;
        };
        let mut s = self.settings.lock().unwrap();
        s.clock_date_format = format.to_string();
        Self::save_locked(&s);
    }

    pub fn set_autostart(&self, enabled: bool) {
        if let Err(e) = set_autostart_registry(enabled) {
            eprintln!("Dynamic Engine: autostart update failed: {e}");
            return;
        }
        let mut s = self.settings.lock().unwrap();
        s.autostart = enabled;
        Self::save_locked(&s);
    }

    pub fn add_shelf_paths(&self, paths: Vec<String>) -> usize {
        self.shelf.lock().unwrap().add(paths)
    }

    pub fn remove_shelf(&self, index: usize) {
        self.shelf.lock().unwrap().remove(index);
    }

    pub fn clear_shelf(&self) {
        self.shelf.lock().unwrap().clear();
    }

    pub fn touch_shelf(&self) {
        self.shelf.lock().unwrap().touch();
    }

    pub fn tick_shelf(&self) {
        let timeout = Duration::from_secs(self.settings.lock().unwrap().island_autoclear_secs);
        let mut shelf = self.shelf.lock().unwrap();
        if shelf.expired(Instant::now(), timeout) {
            shelf.clear();
        }
    }

    /// Returns `(total_count, paths)` for the shelf.
    pub fn shelf_snapshot(&self) -> (usize, Vec<String>) {
        let shelf = self.shelf.lock().unwrap();
        (shelf.paths.len(), shelf.paths.clone())
    }
}

/// Registers (or removes) `"<exe>" --minimized` in HKCU Run.
fn set_autostart_registry(enabled: bool) -> anyhow::Result<()> {
    unsafe {
        let mut key = HKEY::default();
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        );
        if status != ERROR_SUCCESS {
            anyhow::bail!("RegCreateKeyExW failed: {}", status.0);
        }
        let result = if enabled {
            let exe = std::env::current_exe()?;
            let cmd = format!("\"{}\" --minimized", exe.display());
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let st = RegSetValueExW(key, w!("DynamicEngine"), None, REG_SZ, Some(bytes));
            if st == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(anyhow::anyhow!("RegSetValueExW failed: {}", st.0))
            }
        } else {
            let st = RegDeleteValueW(key, w!("DynamicEngine"));
            if st == ERROR_SUCCESS || st == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(anyhow::anyhow!("RegDeleteValueW failed: {}", st.0))
            }
        };
        let _ = RegCloseKey(key);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelf_dedupes_and_expires() {
        let mut shelf = Shelf::default();
        assert_eq!(shelf.add(vec!["C:\\a.txt".into(), "c:\\A.TXT".into(), "C:\\b.txt".into()]), 2);
        assert_eq!(shelf.paths.len(), 2);
        let now = Instant::now();
        assert!(!shelf.expired(now, Duration::from_secs(900)));
        shelf.last_activity = Some(now - Duration::from_secs(901));
        assert!(shelf.expired(now, Duration::from_secs(900)));
        assert!(!shelf.expired(now, Duration::ZERO));
        assert!(shelf.remove(0));
        assert!(!shelf.remove(99));
        shelf.clear();
        assert!(!shelf.expired(now, Duration::from_secs(1)));
    }
}
