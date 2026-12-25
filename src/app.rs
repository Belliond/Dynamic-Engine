//! Shared application state. Lives on the main thread's event loop, but the tray
//! thread and the OLE drop target also mutate it, so everything is behind mutexes.

use crate::config::{Fit, IslandAlign, IslandMode, Profile, Scene, Settings, TaskbarMode};
use crate::telemetry::{
    GpuInfo, Nvml, ProcCpu, SysCpu, TelemetryHistory, TelemetrySample,
};
use crate::weather::WeatherState;
use crate::wallpaper::{EngineCommand, EngineHandle};
use std::path::Path;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

pub const TOAST_MS: u64 = 1900;
pub const TELEMETRY_SAMPLE_MS: u64 = 1000;
pub const CHART_PUSH_MS: u64 = 5000;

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

pub struct AppTelemetry {
    pub proc_cpu: ProcCpu,
    pub sys_cpu: SysCpu,
    pub widget_sys_cpu: SysCpu,
    pub nvml: Nvml,
    pub ram_mb: f64,
    pub cpu_pct: f64,
    pub sys_cpu_pct: f64,
    pub gpu: GpuInfo,
    pub history: TelemetryHistory,
    pub last_sample: Option<Instant>,
    pub last_chart_push: Option<Instant>,
    pub widget_cpu_pct: f64,
    pub widget_ram_mb: f64,
    pub last_widget_sample: Option<Instant>,
}

impl Default for AppTelemetry {
    fn default() -> Self {
        Self {
            proc_cpu: ProcCpu::new(),
            sys_cpu: SysCpu::new(),
            widget_sys_cpu: SysCpu::new(),
            nvml: Nvml::new(),
            ram_mb: 0.0,
            cpu_pct: 0.0,
            sys_cpu_pct: 0.0,
            gpu: GpuInfo::default(),
            history: TelemetryHistory::default(),
            last_sample: None,
            last_chart_push: None,
            widget_cpu_pct: 0.0,
            widget_ram_mb: 0.0,
            last_widget_sample: None,
        }
    }
}

pub struct AppCore {
    pub settings: Mutex<Settings>,
    /// Test seam: when set, settings persist here instead of `%APPDATA%`.
    pub settings_path: Mutex<Option<std::path::PathBuf>>,
    pub engine: EngineHandle,
    pub shelf: Mutex<Shelf>,
    pub activity: Mutex<(String, String)>,
    pub telemetry: Mutex<AppTelemetry>,
    pub weather: Mutex<WeatherState>,
    pub visualizer: Mutex<[f32; 5]>,
    pub toast: Mutex<Option<(String, Instant)>>,
    pub island_timer_secs: AtomicU32,
}

impl AppCore {
    pub fn new(settings: Settings, engine: EngineHandle) -> Arc<Self> {
        Arc::new(Self {
            settings: Mutex::new(settings),
            settings_path: Mutex::new(None),
            engine,
            shelf: Mutex::new(Shelf::default()),
            activity: Mutex::new(("Dynamic Engine".to_string(), "Ready".to_string())),
            telemetry: Mutex::new(AppTelemetry::default()),
            weather: Mutex::new(WeatherState::Disabled),
            visualizer: Mutex::new([0.0; 5]),
            toast: Mutex::new(None),
            island_timer_secs: AtomicU32::new(1500),
        })
    }

    pub fn record_activity(&self, title: impl Into<String>, detail: impl Into<String>) {
        *self.activity.lock().unwrap() = (title.into(), detail.into());
    }

    pub fn show_toast(&self, msg: impl Into<String>) {
        *self.toast.lock().unwrap() = Some((msg.into(), Instant::now()));
    }

    /// Returns the toast text while it is younger than 1.9 s; clears it afterwards.
    pub fn toast_text(&self, now: Instant) -> Option<String> {
        let mut guard = self.toast.lock().unwrap();
        let Some((text, at)) = guard.as_ref() else {
            return None;
        };
        if now.saturating_duration_since(*at) < Duration::from_millis(TOAST_MS) {
            Some(text.clone())
        } else {
            *guard = None;
            None
        }
    }

    fn save_locked(&self, settings: &Settings) {
        let target = self.settings_path.lock().unwrap().clone();
        let result = match target {
            Some(path) => settings.save_to(&path),
            None => settings.save(),
        };
        if let Err(e) = result {
            eprintln!("Dynamic Engine: failed to save settings: {e}");
        }
    }

    pub fn add_wallpaper(&self, path: String) {
        let mut s = self.settings.lock().unwrap();
        s.add_wallpaper(&path);
        self.save_locked(&s);
        let _ = self.engine.tx.send(EngineCommand::SetWallpaper(Some(path.clone())));
        drop(s);
        self.record_activity("Wallpaper", display_name(&path));
    }

    pub fn select_wallpaper(&self, path: &str) {
        let mut s = self.settings.lock().unwrap();
        let Some(stored) = s.library.iter().find(|p| p.eq_ignore_ascii_case(path)).cloned() else {
            return;
        };
        s.active = Some(stored.clone());
        self.save_locked(&s);
        let _ = self.engine.tx.send(EngineCommand::SetWallpaper(Some(stored.clone())));
        drop(s);
        self.record_activity("Wallpaper", display_name(&stored));
    }

    pub fn remove_wallpaper(&self, path: &str) {
        let mut s = self.settings.lock().unwrap();
        let before = s.active.clone();
        s.remove_wallpaper(path);
        let changed = before != s.active;
        if changed {
            let _ = self.engine.tx.send(EngineCommand::SetWallpaper(s.active.clone()));
        }
        self.save_locked(&s);
        let after = s.active.clone();
        drop(s);
        if changed {
            self.record_activity("Wallpaper", after.as_deref().map(display_name).unwrap_or_else(|| "None".to_string()));
        }
    }

    pub fn set_fit(&self, fit: Fit) {
        let mut s = self.settings.lock().unwrap();
        s.fit = fit;
        self.save_locked(&s);
        let _ = self.engine.tx.send(EngineCommand::SetFit(fit));
    }

    pub fn set_paused(&self, paused: bool) {
        let mut s = self.settings.lock().unwrap();
        s.paused = paused;
        self.save_locked(&s);
        let _ = self.engine.tx.send(EngineCommand::SetPaused(paused));
        drop(s);
        self.show_toast(if paused { "Engine paused" } else { "Engine resumed" });
    }

    pub fn set_module_wallpaper(&self, on: bool) {
        let mut s = self.settings.lock().unwrap();
        s.module_wallpaper = on;
        self.save_locked(&s);
        let _ = self.engine.tx.send(EngineCommand::SetModuleWallpaper(on));
    }

    pub fn set_scene(&self, scene: Scene) {
        let mut s = self.settings.lock().unwrap();
        s.scene = scene;
        s.module_wallpaper = true;
        self.save_locked(&s);
        let cmd = scene_config(&s);
        let _ = self.engine.tx.send(EngineCommand::SetModuleWallpaper(true));
        let _ = self.engine.tx.send(cmd);
    }

    pub fn set_scene_speed(&self, speed: f32) {
        let mut s = self.settings.lock().unwrap();
        s.scene_speed = speed.clamp(0.2, 2.5);
        self.save_locked(&s);
        let _ = self.engine.tx.send(scene_config(&s));
    }

    pub fn set_scene_blur(&self, blur: i32) {
        let mut s = self.settings.lock().unwrap();
        s.scene_blur = blur.clamp(0, 16);
        self.save_locked(&s);
        let _ = self.engine.tx.send(scene_config(&s));
    }

    pub fn set_frame_limit(&self, fps: i32) {
        let mut s = self.settings.lock().unwrap();
        let nearest = crate::config::FRAME_LIMITS
            .iter()
            .copied()
            .min_by_key(|f| (f - fps).abs())
            .unwrap_or(60);
        s.frame_limit = nearest;
        self.save_locked(&s);
        let _ = self.engine.tx.send(scene_config(&s));
    }

    pub fn set_pause_on_fullscreen(&self, on: bool) {
        let mut s = self.settings.lock().unwrap();
        s.pause_on_fullscreen = on;
        self.save_locked(&s);
        let _ = self.engine.tx.send(EngineCommand::SetPauseOnFullscreen(on));
        drop(s);
        self.show_toast("Updated");
    }

    pub fn set_island_enabled(&self, enabled: bool) {
        let mut s = self.settings.lock().unwrap();
        s.island_enabled = enabled;
        self.save_locked(&s);
    }

    pub fn set_island_mode(&self, mode: IslandMode) {
        let mut s = self.settings.lock().unwrap();
        s.island_mode = mode;
        self.save_locked(&s);
    }

    pub fn set_island_align(&self, align: IslandAlign) {
        let mut s = self.settings.lock().unwrap();
        s.island_align = align;
        self.save_locked(&s);
    }

    pub fn set_island_offset(&self, offset: i32) {
        let mut s = self.settings.lock().unwrap();
        s.island_offset = offset.clamp(4, 32);
        self.save_locked(&s);
    }

    pub fn cycle_island_mode(&self, enable: bool) {
        let mut s = self.settings.lock().unwrap();
        s.island_mode = crate::island::next_mode(s.island_mode);
        if enable {
            s.island_enabled = true;
        }
        self.save_locked(&s);
    }

    pub fn set_module_taskbar(&self, on: bool) {
        let mut s = self.settings.lock().unwrap();
        s.set_module_taskbar(on);
        self.save_locked(&s);
        crate::taskbar::apply(crate::taskbar::Appearance::from_settings(&s));
    }

    pub fn set_taskbar_mode(&self, mode: TaskbarMode) {
        let mut s = self.settings.lock().unwrap();
        if mode == TaskbarMode::Off {
            s.set_module_taskbar(false);
        } else {
            s.taskbar = mode;
            s.module_taskbar = true;
        }
        self.save_locked(&s);
        crate::taskbar::apply(crate::taskbar::Appearance::from_settings(&s));
    }

    pub fn set_taskbar_opacity(&self, opacity: i32) {
        let mut s = self.settings.lock().unwrap();
        s.taskbar_opacity = opacity.clamp(0, 95);
        self.save_locked(&s);
        crate::taskbar::apply(crate::taskbar::Appearance::from_settings(&s));
    }

    pub fn set_taskbar_tint(&self, tint: [u8; 3]) {
        let mut s = self.settings.lock().unwrap();
        s.taskbar_tint = tint;
        self.save_locked(&s);
        crate::taskbar::apply(crate::taskbar::Appearance::from_settings(&s));
    }

    pub fn set_taskbar_floating(&self, on: bool) {
        let mut s = self.settings.lock().unwrap();
        s.taskbar_floating = on;
        self.save_locked(&s);
        crate::taskbar::apply(crate::taskbar::Appearance::from_settings(&s));
    }

    pub fn set_taskbar_border(&self, on: bool) {
        let mut s = self.settings.lock().unwrap();
        s.taskbar_border = on;
        self.save_locked(&s);
        crate::taskbar::apply(crate::taskbar::Appearance::from_settings(&s));
    }

    pub fn set_module_widgets(&self, on: bool) {
        let mut s = self.settings.lock().unwrap();
        s.module_widgets = on;
        self.save_locked(&s);
    }

    pub fn set_widget_clock(&self, on: bool) {
        self.set_widget_toggle(|s| s.widget_clock = on);
    }

    pub fn set_widget_telemetry(&self, on: bool) {
        self.set_widget_toggle(|s| s.widget_telemetry = on);
    }

    pub fn set_widget_weather(&self, on: bool) {
        self.set_widget_toggle(|s| s.widget_weather = on);
    }

    pub fn set_widget_visualizer(&self, on: bool) {
        self.set_widget_toggle(|s| s.widget_visualizer = on);
    }

    fn set_widget_toggle(&self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.settings.lock().unwrap();
        f(&mut s);
        s.module_widgets = true;
        self.save_locked(&s);
    }

    pub fn set_widget_opacity(&self, opacity: i32) {
        let mut s = self.settings.lock().unwrap();
        s.widget_opacity = opacity.clamp(25, 100);
        self.save_locked(&s);
    }

    pub fn set_profile(&self, profile: Profile) {
        let mut s = self.settings.lock().unwrap();
        s.apply_profile(profile);
        self.save_locked(&s);
        let cmd = scene_config(&s);
        crate::taskbar::apply(crate::taskbar::Appearance::from_settings(&s));
        drop(s);
        let _ = self.engine.tx.send(cmd);
        let label = profile_label(profile);
        self.record_activity(format!("{label} profile"), "Applied");
        self.show_toast(format!("{label} profile"));
    }

    pub fn cycle_profile(&self) {
        let next = match self.settings.lock().unwrap().profile {
            Profile::Work => Profile::Gaming,
            Profile::Gaming => Profile::Minimal,
            Profile::Minimal => Profile::Work,
        };
        self.set_profile(next);
    }

    pub fn reset_to_work(&self) {
        let mut s = self.settings.lock().unwrap();
        s.apply_profile(Profile::Work);
        s.paused = false;
        s.module_wallpaper = true;
        s.module_taskbar = true;
        s.module_widgets = true;
        s.island_enabled = true;
        self.save_locked(&s);
        let cmd = scene_config(&s);
        crate::taskbar::apply(crate::taskbar::Appearance::from_settings(&s));
        drop(s);
        let _ = self.engine.tx.send(EngineCommand::SetPaused(false));
        let _ = self.engine.tx.send(EngineCommand::SetModuleWallpaper(true));
        let _ = self.engine.tx.send(cmd);
        self.record_activity("Reset to Work", "All modules on");
        self.show_toast("Reset to Work");
    }

    pub fn set_clock_enabled(&self, enabled: bool) {
        let mut s = self.settings.lock().unwrap();
        s.clock_enabled = enabled;
        self.save_locked(&s);
    }

    pub fn set_clock_position(&self, x: i32, y: i32) {
        let mut s = self.settings.lock().unwrap();
        s.clock_x = x;
        s.clock_y = y;
        self.save_locked(&s);
    }

    pub fn set_clock_scale(&self, value: i32) {
        let mut s = self.settings.lock().unwrap();
        s.clock_scale = value.clamp(crate::config::CLOCK_SCALE_MIN, crate::config::CLOCK_SCALE_MAX);
        self.save_locked(&s);
    }

    pub fn set_clock_24h(&self, enabled: bool) {
        let mut s = self.settings.lock().unwrap();
        s.clock_24h = enabled;
        self.save_locked(&s);
    }

    pub fn set_clock_date_format(&self, index: usize) {
        let Some(format) = crate::config::CLOCK_DATE_FORMATS.get(index) else {
            return;
        };
        let mut s = self.settings.lock().unwrap();
        s.clock_date_format = format.to_string();
        self.save_locked(&s);
    }

    pub fn set_autostart(&self, enabled: bool) {
        if let Err(e) = set_autostart_registry(enabled) {
            eprintln!("Dynamic Engine: autostart update failed: {e}");
            return;
        }
        let mut s = self.settings.lock().unwrap();
        s.autostart = enabled;
        self.save_locked(&s);
        drop(s);
        self.show_toast("Updated");
    }

    /// Samples process CPU, system CPU, NVML and RAM at most once a second. Chart
    /// history gets a sample every 5 s while the engine is not paused.
    pub fn sample_telemetry(&self, now: Instant) {
        let mut tel = self.telemetry.lock().unwrap();
        if tel
            .last_sample
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(TELEMETRY_SAMPLE_MS))
        {
            return;
        }
        tel.last_sample = Some(now);
        tel.cpu_pct = tel.proc_cpu.sample();
        tel.sys_cpu_pct = tel.sys_cpu.sample();
        tel.gpu = tel.nvml.query();
        tel.ram_mb = crate::wallpaper::current_ram_mb();
        let paused = self.settings.lock().unwrap().paused;
        if !paused
            && tel
                .last_chart_push
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(CHART_PUSH_MS))
        {
            tel.last_chart_push = Some(now);
            let sample = TelemetrySample { ram_mb: tel.ram_mb, cpu_pct: tel.cpu_pct };
            tel.history.push(sample);
        }
    }

    /// 1 s cadence for the desktop counters widget, independent of the settings UI.
    pub fn sample_widget_counters(&self, now: Instant) {
        let mut tel = self.telemetry.lock().unwrap();
        if tel.last_widget_sample.is_some_and(|t| {
            now.saturating_duration_since(t) < Duration::from_millis(TELEMETRY_SAMPLE_MS)
        }) {
            return;
        }
        tel.last_widget_sample = Some(now);
        tel.widget_cpu_pct = tel.sys_cpu.sample();
        tel.widget_ram_mb = crate::wallpaper::current_ram_mb();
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

fn profile_label(p: Profile) -> &'static str {
    match p {
        Profile::Work => "Work",
        Profile::Gaming => "Gaming",
        Profile::Minimal => "Minimal",
    }
}

fn scene_config(s: &Settings) -> EngineCommand {
    EngineCommand::SetSceneConfig {
        scene: s.scene,
        speed: s.scene_speed,
        blur: s.scene_blur,
        fps: s.frame_limit,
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
    use crate::wallpaper::{EngineStatus, PerfInfo};
    use std::sync::mpsc::Receiver;

    fn test_core(settings: Settings) -> (Arc<AppCore>, Receiver<EngineCommand>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let engine = EngineHandle {
            tx,
            status: Arc::new(Mutex::new(EngineStatus::Stopped)),
            perf: Arc::new(Mutex::new(PerfInfo::default())),
            preview: Arc::new(Mutex::new(crate::wallpaper::PreviewState::default())),
            join: Mutex::new(None),
        };
        let core = AppCore::new(settings, engine);
        let path = std::env::temp_dir().join(format!(
            "dynamic-engine-test-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        *core.settings_path.lock().unwrap() = Some(path);
        (core, rx)
    }

    fn drain(rx: &Receiver<EngineCommand>) -> Vec<EngineCommand> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            out.push(cmd);
        }
        out
    }

    #[test]
    fn profile_switch_saves_and_sends_scene_config() {
        let (core, rx) = test_core(Settings::default());
        core.set_profile(Profile::Minimal);
        let s = core.settings.lock().unwrap().clone();
        assert_eq!(s.profile, Profile::Minimal);
        assert_eq!(s.scene, Scene::Waves);
        assert_eq!(s.taskbar, TaskbarMode::Blur);
        let saved = Settings::load_from(core.settings_path.lock().unwrap().as_deref().unwrap());
        assert_eq!(saved.profile, Profile::Minimal);
        assert_eq!(saved.scene, Scene::Waves);
        let cmds = drain(&rx);
        assert!(cmds.iter().any(|c| matches!(
            c,
            EngineCommand::SetSceneConfig { scene: Scene::Waves, speed, blur: 2, fps: 60 }
                if (*speed - 0.6).abs() < 1e-6
        )), "got {cmds:?}");
        assert_eq!(core.activity.lock().unwrap().0, "Minimal profile");
        let now = Instant::now();
        assert_eq!(core.toast_text(now).as_deref(), Some("Minimal profile"));
        let _ = std::fs::remove_file(core.settings_path.lock().unwrap().as_deref().unwrap());
    }

    #[test]
    fn reset_to_work_enables_all_modules() {
        let (core, rx) = test_core(Settings::default());
        {
            let mut s = core.settings.lock().unwrap();
            s.module_wallpaper = false;
            s.module_taskbar = false;
            s.module_widgets = false;
            s.island_enabled = false;
            s.paused = true;
            s.profile = Profile::Minimal;
        }
        core.reset_to_work();
        let s = core.settings.lock().unwrap().clone();
        assert_eq!(s.profile, Profile::Work);
        assert!(!s.paused);
        assert!(s.module_wallpaper);
        assert!(s.module_taskbar);
        assert!(s.module_widgets);
        assert!(s.island_enabled);
        let cmds = drain(&rx);
        assert!(cmds.iter().any(|c| matches!(c, EngineCommand::SetPaused(false))));
        assert!(cmds.iter().any(|c| matches!(c, EngineCommand::SetModuleWallpaper(true))));
        assert!(cmds.iter().any(|c| matches!(c, EngineCommand::SetSceneConfig { .. })));
        let _ = std::fs::remove_file(core.settings_path.lock().unwrap().as_deref().unwrap());
    }

    #[test]
    fn cycle_island_mode_order_and_optional_enable() {
        let (core, _rx) = test_core(Settings::default());
        {
            let mut s = core.settings.lock().unwrap();
            s.island_enabled = false;
            s.island_mode = IslandMode::Idle;
        }
        core.cycle_island_mode(false);
        assert_eq!(core.settings.lock().unwrap().island_mode, IslandMode::Timer);
        assert!(!core.settings.lock().unwrap().island_enabled);
        core.cycle_island_mode(false);
        assert_eq!(core.settings.lock().unwrap().island_mode, IslandMode::Notice);
        core.cycle_island_mode(true);
        assert_eq!(core.settings.lock().unwrap().island_mode, IslandMode::Idle);
        assert!(core.settings.lock().unwrap().island_enabled);
        let _ = std::fs::remove_file(core.settings_path.lock().unwrap().as_deref().unwrap());
    }

    #[test]
    fn widget_toggle_enables_module() {
        let (core, _rx) = test_core(Settings::default());
        core.settings.lock().unwrap().module_widgets = false;
        core.set_widget_clock(true);
        {
            let s = core.settings.lock().unwrap();
            assert!(s.widget_clock);
            assert!(s.module_widgets);
        }
        core.settings.lock().unwrap().module_widgets = false;
        core.set_widget_weather(true);
        assert!(core.settings.lock().unwrap().module_widgets);
        assert!(core.settings.lock().unwrap().widget_weather);
        let _ = std::fs::remove_file(core.settings_path.lock().unwrap().as_deref().unwrap());
    }

    #[test]
    fn toast_expires_after_1900ms() {
        let (core, _rx) = test_core(Settings::default());
        core.show_toast("Updated");
        let now = Instant::now();
        assert_eq!(core.toast_text(now).as_deref(), Some("Updated"));
        assert_eq!(core.toast_text(now + Duration::from_millis(1899)).as_deref(), Some("Updated"));
        assert_eq!(core.toast_text(now + Duration::from_millis(1900)), None);
        // Cleared once expired.
        assert_eq!(core.toast_text(now + Duration::from_millis(2000)), None);
        let _ = std::fs::remove_file(core.settings_path.lock().unwrap().as_deref().unwrap());
    }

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
