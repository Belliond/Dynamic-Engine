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
    Blur,
    Acrylic,
    Opaque,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scene {
    Mydesktop,
    Aurora,
    Grid,
    Waves,
    Stars,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Work,
    Gaming,
    Minimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IslandMode {
    Idle,
    Timer,
    Notice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IslandAlign {
    Left,
    Center,
    Right,
}

pub const TASKBAR_TINTS: [(u8, u8, u8); 5] = [
    (6, 11, 21),
    (13, 24, 46),
    (20, 34, 58),
    (24, 30, 42),
    (210, 225, 245),
];

pub const FRAME_LIMITS: [i32; 3] = [30, 60, 120];

/// Converts a `TASKBAR_TINTS` swatch into the `taskbar_tint` array representation.
const fn tint_rgb(index: usize) -> [u8; 3] {
    let (r, g, b) = TASKBAR_TINTS[index];
    [r, g, b]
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
    pub profile: Profile,
    pub module_wallpaper: bool,
    pub module_taskbar: bool,
    pub scene: Scene,
    pub scene_speed: f32,
    pub scene_blur: i32,
    pub frame_limit: i32,
    pub taskbar_opacity: i32,
    pub taskbar_tint: [u8; 3],
    pub taskbar_floating: bool,
    pub taskbar_border: bool,
    pub island_mode: IslandMode,
    pub island_align: IslandAlign,
    pub island_offset: i32,
    pub module_widgets: bool,
    pub widget_clock: bool,
    pub widget_telemetry: bool,
    pub widget_weather: bool,
    pub widget_visualizer: bool,
    pub widget_opacity: i32,
    pub pause_on_fullscreen: bool,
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
            taskbar: TaskbarMode::Clear,
            clock_enabled: true,
            clock_x: 0,
            clock_y: 0,
            clock_scale: 100,
            clock_24h: true,
            clock_date_format: CLOCK_DATE_FORMATS[0].to_string(),
            profile: Profile::Work,
            module_wallpaper: true,
            module_taskbar: true,
            scene: Scene::Mydesktop,
            scene_speed: 1.0,
            scene_blur: 0,
            frame_limit: FRAME_LIMITS[1],
            taskbar_opacity: 10,
            taskbar_tint: tint_rgb(0),
            taskbar_floating: false,
            taskbar_border: false,
            island_mode: IslandMode::Idle,
            island_align: IslandAlign::Center,
            island_offset: 12,
            module_widgets: true,
            widget_clock: false,
            widget_telemetry: false,
            widget_weather: false,
            widget_visualizer: false,
            widget_opacity: 100,
            pause_on_fullscreen: true,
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
            .and_then(|s| Self::migrate_legacy(s.trim_start_matches('\u{feff}')))
            .unwrap_or_default()
    }

    /// Parses a settings file, upgrading legacy files that predate `module_taskbar`.
    /// Returns `None` when `raw` is not valid settings JSON.
    pub fn migrate_legacy(raw: &str) -> Option<Settings> {
        let value: serde_json::Value = serde_json::from_str(raw).ok()?;
        let has_module_taskbar = value.get("module_taskbar").is_some();
        let was_off = value.get("taskbar").and_then(|t| t.as_str()) == Some("off");
        let mut settings: Settings = serde_json::from_value(value).ok()?;
        if !has_module_taskbar {
            // Legacy file: the module was on unless the stored mode was `off`.
            settings.module_taskbar = !was_off;
        }
        // `taskbar` holds the last non-off mode; `module_taskbar` is the on/off switch.
        if settings.taskbar == TaskbarMode::Off {
            settings.taskbar = TaskbarMode::Clear;
        }
        Some(settings)
    }

    pub fn effective_taskbar(&self) -> TaskbarMode {
        if self.module_taskbar {
            self.taskbar
        } else {
            TaskbarMode::Off
        }
    }

    pub fn set_module_taskbar(&mut self, on: bool) {
        if on && self.taskbar == TaskbarMode::Off {
            self.taskbar = TaskbarMode::Clear;
        }
        self.module_taskbar = on;
    }

    /// Writes the profile bundle. Modules, `island_enabled`, `frame_limit`, clock fields,
    /// `autostart` and `pause_on_fullscreen` are intentionally left untouched.
    pub fn apply_profile(&mut self, p: Profile) {
        struct Bundle {
            scene: Scene,
            speed: f32,
            blur: i32,
            mode: TaskbarMode,
            opacity: i32,
            tint: [u8; 3],
            floating: bool,
            border: bool,
            offset: i32,
            clock: bool,
            telemetry: bool,
            widget_opacity: i32,
        }
        let b = match p {
            Profile::Work => Bundle {
                scene: Scene::Mydesktop,
                speed: 0.9,
                blur: 0,
                mode: TaskbarMode::Clear,
                opacity: 10,
                tint: tint_rgb(0),
                floating: false,
                border: false,
                offset: 12,
                clock: false,
                telemetry: false,
                widget_opacity: 100,
            },
            Profile::Gaming => Bundle {
                scene: Scene::Grid,
                speed: 0.4,
                blur: 4,
                mode: TaskbarMode::Clear,
                opacity: 8,
                tint: tint_rgb(0),
                floating: false,
                border: false,
                offset: 8,
                clock: false,
                telemetry: true,
                widget_opacity: 85,
            },
            Profile::Minimal => Bundle {
                scene: Scene::Waves,
                speed: 0.6,
                blur: 2,
                mode: TaskbarMode::Blur,
                opacity: 28,
                tint: tint_rgb(1),
                floating: true,
                border: true,
                offset: 12,
                clock: true,
                telemetry: false,
                widget_opacity: 90,
            },
        };
        self.profile = p;
        self.scene = b.scene;
        self.scene_speed = b.speed;
        self.scene_blur = b.blur;
        self.taskbar = b.mode;
        self.taskbar_opacity = b.opacity;
        self.taskbar_tint = b.tint;
        self.taskbar_floating = b.floating;
        self.taskbar_border = b.border;
        self.island_mode = IslandMode::Idle;
        self.island_align = IslandAlign::Center;
        self.island_offset = b.offset;
        self.widget_clock = b.clock;
        self.widget_telemetry = b.telemetry;
        self.widget_weather = false;
        self.widget_visualizer = false;
        self.widget_opacity = b.widget_opacity;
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

    fn load_raw(json: &str, name: &str) -> Settings {
        let dir = std::env::temp_dir().join(format!("de-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, json).unwrap();
        let loaded = Settings::load_from(&path);
        let _ = std::fs::remove_dir_all(&dir);
        loaded
    }

    #[test]
    fn legacy_file_defaults_new_fields() {
        let s = load_raw("{\"fit\":\"fit\",\"taskbar\":\"acrylic\"}", "legacy-defaults");
        assert_eq!(s.fit, Fit::Fit);
        assert!(s.module_taskbar);
        assert_eq!(s.taskbar, TaskbarMode::Acrylic);
        assert_eq!(s.profile, Profile::Work);
        assert_eq!(s.scene, Scene::Mydesktop);
        assert_eq!(s.scene_speed, 1.0);
        assert_eq!(s.scene_blur, 0);
        assert_eq!(s.frame_limit, 60);
        assert!(s.pause_on_fullscreen);
        assert!(s.module_wallpaper);
        assert_eq!(s.taskbar_opacity, 10);
        assert_eq!(s.taskbar_tint, [6, 11, 21]);
        assert!(!s.taskbar_floating);
        assert!(!s.taskbar_border);
        assert_eq!(s.island_mode, IslandMode::Idle);
        assert_eq!(s.island_align, IslandAlign::Center);
        assert_eq!(s.island_offset, 12);
        assert!(s.module_widgets);
        assert!(!s.widget_clock);
        assert!(!s.widget_telemetry);
        assert!(!s.widget_weather);
        assert!(!s.widget_visualizer);
        assert_eq!(s.widget_opacity, 100);
    }

    #[test]
    fn legacy_taskbar_off_migrates_to_module_off() {
        let s = load_raw("{\"taskbar\":\"off\"}", "legacy-off");
        assert!(!s.module_taskbar);
        assert_eq!(s.taskbar, TaskbarMode::Clear);
        assert_eq!(s.effective_taskbar(), TaskbarMode::Off);
    }

    #[test]
    fn new_taskbar_fields_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "de-test-{}-taskbar-roundtrip",
            std::process::id()
        ));
        let path = dir.join("settings.json");
        let mut s = Settings::default();
        s.taskbar = TaskbarMode::Blur;
        s.taskbar_opacity = 28;
        s.taskbar_tint = [13, 24, 46];
        s.taskbar_floating = true;
        s.taskbar_border = true;
        s.save_to(&path).unwrap();
        let loaded = Settings::load_from(&path);
        assert_eq!(loaded, s);
        assert_eq!(loaded.taskbar, TaskbarMode::Blur);
        assert_eq!(loaded.taskbar_opacity, 28);
        assert_eq!(loaded.taskbar_tint, [13, 24, 46]);
        assert!(loaded.taskbar_floating);
        assert!(loaded.taskbar_border);

        s.taskbar = TaskbarMode::Opaque;
        s.taskbar_opacity = 50;
        s.taskbar_tint = [210, 225, 245];
        s.taskbar_floating = false;
        s.taskbar_border = false;
        s.save_to(&path).unwrap();
        let loaded = Settings::load_from(&path);
        assert_eq!(loaded, s);
        assert_eq!(loaded.taskbar, TaskbarMode::Opaque);
        assert_eq!(loaded.taskbar_opacity, 50);
        assert_eq!(loaded.taskbar_tint, [210, 225, 245]);
        assert!(!loaded.taskbar_floating);
        assert!(!loaded.taskbar_border);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profiles_match_html_bundles() {
        struct Bundle {
            scene: Scene,
            speed: f32,
            blur: i32,
            mode: TaskbarMode,
            opacity: i32,
            tint: [u8; 3],
            floating: bool,
            border: bool,
            island_mode: IslandMode,
            island_align: IslandAlign,
            island_offset: i32,
            clock: bool,
            telemetry: bool,
            weather: bool,
            visualizer: bool,
            widget_opacity: i32,
        }
        let cases = [
            (
                Profile::Work,
                Bundle {
                    scene: Scene::Mydesktop,
                    speed: 0.9,
                    blur: 0,
                    mode: TaskbarMode::Clear,
                    opacity: 10,
                    tint: [6, 11, 21],
                    floating: false,
                    border: false,
                    island_mode: IslandMode::Idle,
                    island_align: IslandAlign::Center,
                    island_offset: 12,
                    clock: false,
                    telemetry: false,
                    weather: false,
                    visualizer: false,
                    widget_opacity: 100,
                },
            ),
            (
                Profile::Gaming,
                Bundle {
                    scene: Scene::Grid,
                    speed: 0.4,
                    blur: 4,
                    mode: TaskbarMode::Clear,
                    opacity: 8,
                    tint: [6, 11, 21],
                    floating: false,
                    border: false,
                    island_mode: IslandMode::Idle,
                    island_align: IslandAlign::Center,
                    island_offset: 8,
                    clock: false,
                    telemetry: true,
                    weather: false,
                    visualizer: false,
                    widget_opacity: 85,
                },
            ),
            (
                Profile::Minimal,
                Bundle {
                    scene: Scene::Waves,
                    speed: 0.6,
                    blur: 2,
                    mode: TaskbarMode::Blur,
                    opacity: 28,
                    tint: [13, 24, 46],
                    floating: true,
                    border: true,
                    island_mode: IslandMode::Idle,
                    island_align: IslandAlign::Center,
                    island_offset: 12,
                    clock: true,
                    telemetry: false,
                    weather: false,
                    visualizer: false,
                    widget_opacity: 90,
                },
            ),
        ];
        for (profile, b) in cases {
            let mut s = Settings::default();
            // Fields a profile must not touch, set to non-default sentinels.
            s.module_wallpaper = false;
            s.module_taskbar = false;
            s.module_widgets = false;
            s.island_enabled = false;
            s.frame_limit = 30;
            s.clock_enabled = false;
            s.clock_x = -40;
            s.clock_y = 25;
            s.clock_scale = 150;
            s.clock_24h = false;
            s.clock_date_format = "%d %B, %Y".to_string();
            s.autostart = true;
            s.pause_on_fullscreen = false;
            s.fit = Fit::Fit;
            s.paused = true;
            s.island_autoclear_secs = 42;
            s.library.push("C:\\wallpapers\\a.mp4".to_string());
            s.active = Some("C:\\wallpapers\\a.mp4".to_string());
            // Bundle fields, set to values that differ from the expected bundle.
            s.scene = Scene::Stars;
            s.scene_speed = 2.5;
            s.scene_blur = 9;
            s.taskbar = TaskbarMode::Opaque;
            s.taskbar_opacity = 90;
            s.taskbar_tint = [9, 9, 9];
            s.taskbar_floating = !b.floating;
            s.taskbar_border = !b.border;
            s.island_mode = IslandMode::Notice;
            s.island_align = IslandAlign::Right;
            s.island_offset = 30;
            s.widget_clock = !b.clock;
            s.widget_telemetry = !b.telemetry;
            s.widget_weather = !b.weather;
            s.widget_visualizer = !b.visualizer;
            s.widget_opacity = 40;

            s.apply_profile(profile);

            assert_eq!(s.profile, profile);
            assert_eq!(s.scene, b.scene);
            assert_eq!(s.scene_speed, b.speed);
            assert_eq!(s.scene_blur, b.blur);
            assert_eq!(s.taskbar, b.mode);
            assert_eq!(s.taskbar_opacity, b.opacity);
            assert_eq!(s.taskbar_tint, b.tint);
            assert_eq!(s.taskbar_floating, b.floating);
            assert_eq!(s.taskbar_border, b.border);
            assert_eq!(s.island_mode, b.island_mode);
            assert_eq!(s.island_align, b.island_align);
            assert_eq!(s.island_offset, b.island_offset);
            assert_eq!(s.widget_clock, b.clock);
            assert_eq!(s.widget_telemetry, b.telemetry);
            assert_eq!(s.widget_weather, b.weather);
            assert_eq!(s.widget_visualizer, b.visualizer);
            assert_eq!(s.widget_opacity, b.widget_opacity);
            assert!(!s.module_wallpaper);
            assert!(!s.module_taskbar);
            assert!(!s.module_widgets);
            assert!(!s.island_enabled);
            assert_eq!(s.frame_limit, 30);
            assert!(!s.clock_enabled);
            assert_eq!(s.clock_x, -40);
            assert_eq!(s.clock_y, 25);
            assert_eq!(s.clock_scale, 150);
            assert!(!s.clock_24h);
            assert_eq!(s.clock_date_format, "%d %B, %Y");
            assert!(s.autostart);
            assert!(!s.pause_on_fullscreen);
            assert_eq!(s.fit, Fit::Fit);
            assert!(s.paused);
            assert_eq!(s.island_autoclear_secs, 42);
            assert_eq!(s.library.len(), 1);
            assert_eq!(s.active.as_deref(), Some("C:\\wallpapers\\a.mp4"));
        }
    }

    #[test]
    fn effective_taskbar_off_when_module_off() {
        let mut s = Settings::default();
        s.taskbar = TaskbarMode::Blur;
        s.module_taskbar = false;
        assert_eq!(s.effective_taskbar(), TaskbarMode::Off);
        s.module_taskbar = true;
        assert_eq!(s.effective_taskbar(), TaskbarMode::Blur);
    }

    #[test]
    fn toggle_module_keeps_last_mode() {
        let mut s = Settings::default();
        s.taskbar = TaskbarMode::Blur;
        s.set_module_taskbar(false);
        assert_eq!(s.effective_taskbar(), TaskbarMode::Off);
        assert_eq!(s.taskbar, TaskbarMode::Blur);
        assert!(!s.module_taskbar);
        s.set_module_taskbar(true);
        assert_eq!(s.effective_taskbar(), TaskbarMode::Blur);
        assert_eq!(s.taskbar, TaskbarMode::Blur);
        assert!(s.module_taskbar);
        // Turning the module on from a raw Off falls back to Clear.
        s.taskbar = TaskbarMode::Off;
        s.set_module_taskbar(true);
        assert_eq!(s.taskbar, TaskbarMode::Clear);
        assert_eq!(s.effective_taskbar(), TaskbarMode::Clear);
    }

    #[test]
    fn explicit_module_flag_respected_and_off_normalizes() {
        let s =
            Settings::migrate_legacy("{\"module_taskbar\":false,\"taskbar\":\"blur\"}").unwrap();
        assert!(!s.module_taskbar);
        assert_eq!(s.taskbar, TaskbarMode::Blur);
        assert_eq!(s.effective_taskbar(), TaskbarMode::Off);
        let s = Settings::migrate_legacy("{\"module_taskbar\":true,\"taskbar\":\"off\"}").unwrap();
        assert!(s.module_taskbar);
        assert_eq!(s.taskbar, TaskbarMode::Clear);
        assert!(Settings::migrate_legacy("{not json").is_none());
    }

    #[test]
    fn defaults_and_constants_match_spec() {
        let s = Settings::default();
        assert_eq!(s.fit, Fit::Fill);
        assert!(!s.paused);
        assert!(s.island_enabled);
        assert_eq!(s.island_autoclear_secs, 900);
        assert!(!s.autostart);
        assert_eq!(s.taskbar, TaskbarMode::Clear);
        assert!(s.clock_enabled);
        assert_eq!(s.clock_scale, 100);
        assert!(s.clock_24h);
        assert_eq!(s.clock_date_format, CLOCK_DATE_FORMATS[0]);
        assert_eq!(s.profile, Profile::Work);
        assert!(s.module_wallpaper);
        assert!(s.module_taskbar);
        assert_eq!(s.scene, Scene::Mydesktop);
        assert_eq!(s.scene_speed, 1.0);
        assert_eq!(s.scene_blur, 0);
        assert_eq!(s.frame_limit, 60);
        assert_eq!(s.taskbar_opacity, 10);
        assert_eq!(s.taskbar_tint, [6, 11, 21]);
        assert!(!s.taskbar_floating);
        assert!(!s.taskbar_border);
        assert_eq!(s.island_mode, IslandMode::Idle);
        assert_eq!(s.island_align, IslandAlign::Center);
        assert_eq!(s.island_offset, 12);
        assert!(s.module_widgets);
        assert!(!s.widget_clock);
        assert!(!s.widget_telemetry);
        assert!(!s.widget_weather);
        assert!(!s.widget_visualizer);
        assert_eq!(s.widget_opacity, 100);
        assert!(s.pause_on_fullscreen);
        assert_eq!(
            TASKBAR_TINTS,
            [
                (6, 11, 21),
                (13, 24, 46),
                (20, 34, 58),
                (24, 30, 42),
                (210, 225, 245)
            ]
        );
        assert_eq!(FRAME_LIMITS, [30, 60, 120]);
    }

    #[test]
    fn enums_serialize_lowercase() {
        assert_eq!(serde_json::to_string(&TaskbarMode::Blur).unwrap(), "\"blur\"");
        assert_eq!(serde_json::to_string(&TaskbarMode::Opaque).unwrap(), "\"opaque\"");
        assert_eq!(serde_json::to_string(&Scene::Mydesktop).unwrap(), "\"mydesktop\"");
        assert_eq!(serde_json::to_string(&Profile::Gaming).unwrap(), "\"gaming\"");
        assert_eq!(serde_json::to_string(&IslandMode::Notice).unwrap(), "\"notice\"");
        assert_eq!(serde_json::to_string(&IslandAlign::Right).unwrap(), "\"right\"");
    }
}
