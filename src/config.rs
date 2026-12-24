use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fit {
    Fill,
    Fit,
    Stretch,
    Center,
}

impl Fit {
    pub const ALL: [Fit; 4] = [Fit::Fill, Fit::Fit, Fit::Stretch, Fit::Center];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskbarMode {
    Off,
    Clear,
    Acrylic,
}

pub const CLOCK_SCALE_MIN: i32 = 50;
pub const CLOCK_SCALE_MAX: i32 = 200;

pub const CLOCK_DATE_FORMATS: [&str; 4] = [
    "%d %b %Y",
    "%d %B %Y",
    "%d %B, %Y",
    "%d %B, %Y.",
];
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub library: Vec<String>,
    pub active: Option<String>,
    pub fit: Fit,
    pub paused: bool,
    pub island_enabled: bool,
    pub island_autoclear_secs: u64,
    pub autostart: bool,
    pub taskbar: TaskbarMode,
    pub clock_enabled: bool,
    /// Offset of the clock center from the primary work-area center, in physical pixels.
    pub clock_x: i32,
    pub clock_y: i32,
    /// Size percentage of the widget (100 = base size).
    pub clock_scale: i32,
    pub clock_24h: bool,
    pub clock_date_format: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            library: Vec::new(),
            active: None,
            fit: Fit::Fill,
            paused: false,
            island_enabled: true,
            island_autoclear_secs: 900,
            autostart: false,
            taskbar: TaskbarMode::Off,
            clock_enabled: true,
            clock_x: 0,
            clock_y: 0,
            clock_scale: 100,
            clock_24h: true,
            clock_date_format: CLOCK_DATE_FORMATS[0].to_string(),
        }
    }
}

pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("DynamicEngine")
}

pub fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

impl Settings {
    pub fn load() -> Self {
        Self::load_from(&settings_path())
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&settings_path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_string_pretty(self).expect("settings serialize");
        // Atomic replace so a crash mid-write cannot leave a corrupt settings file.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// Adds a wallpaper path to the library and makes it active. Returns true if newly added.
    pub fn add_wallpaper(&mut self, path: &str) -> bool {
        let is_new = !self.library.iter().any(|p| p.eq_ignore_ascii_case(path));
        if is_new {
            self.library.push(path.to_string());
        }
        self.active = Some(path.to_string());
        is_new
    }

    pub fn remove_wallpaper(&mut self, path: &str) {
        self.library.retain(|p| !p.eq_ignore_ascii_case(path));
        if self.active.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(path)) {
            self.active = self.library.first().cloned();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_save_load() {
        let dir = std::env::temp_dir().join(format!("de-test-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut s = Settings::default();
        assert!(s.add_wallpaper("C:\\wallpapers\\a.mp4"));
        assert!(!s.add_wallpaper("c:\\WALLPAPERS\\A.MP4"));
        assert!(s.add_wallpaper("C:\\wallpapers\\b.gif"));
        s.fit = Fit::Fit;
        s.island_enabled = false;
        s.taskbar = TaskbarMode::Acrylic;
        s.clock_x = -40;
        s.clock_y = 25;
        s.clock_scale = 150;
        s.clock_date_format = "%d %B, %Y".to_string();
        s.save_to(&path).unwrap();
        let loaded = Settings::load_from(&path);
        assert_eq!(s, loaded);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_corrupt_file_gives_defaults() {
        let path = std::env::temp_dir().join("de-test-missing-xyz.json");
        let _ = std::fs::remove_file(&path);
        assert_eq!(Settings::load_from(&path), Settings::default());
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        std::fs::write(&path, "\u{feff}{\"fit\":\"fit\"}").unwrap();
        assert_eq!(Settings::load_from(&path).fit, Fit::Fit);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn remove_active_falls_back_to_first_remaining() {
        let mut s = Settings::default();
        s.add_wallpaper("a.mp4");
        s.add_wallpaper("b.gif");
        s.remove_wallpaper("b.gif");
        assert_eq!(s.active.as_deref(), Some("a.mp4"));
        s.remove_wallpaper("a.mp4");
        assert_eq!(s.active, None);
    }
}
