//! Library window: Slint callbacks and periodic state -> UI refresh.

use crate::app::{display_name, AppCore};
use crate::config::{
    Fit, IslandAlign, IslandMode, Profile, Scene, TaskbarMode, CLOCK_DATE_FORMATS, FRAME_LIMITS,
    TASKBAR_TINTS,
};
use crate::wallpaper::EngineStatus;
use crate::{LibraryWindow, WallpaperRow};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT, SYSTEMTIME};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClientRect, GetWindowRect, IsIconic, IsWindowVisible, SetForegroundWindow,
    SetWindowPos, ShowWindow, WindowFromPoint, GA_ROOT, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SW_MINIMIZE, SW_RESTORE,
};

/// Active wallpaper path last turned into a preview image (diffed to avoid reloading).
static PREVIEW_PATH: Mutex<Option<String>> = Mutex::new(None);

/// Last live-preview generation pushed into the Slint image. The engine bumps
/// its generation on every published frame and on clear, so equal values mean
/// there is nothing new to copy.
static PREVIEW_SEQ: Mutex<u64> = Mutex::new(0);

pub fn hwnd_of(window: &slint::Window) -> Option<HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = window.window_handle();
    let raw = handle.window_handle().ok()?;
    match raw.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut std::ffi::c_void)),
        _ => None,
    }
}

/// True when the library window is actually on screen and not covered:
/// visible, not minimized, not DWM-cloaked, and the top-level window at its
/// client center is the library itself. Used to gate the live preview so a
/// hidden/minimized/occluded window does no engine or UI preview work.
pub fn on_screen(window: &LibraryWindow) -> bool {
    let Some(hwnd) = hwnd_of(&window.window()) else {
        return false;
    };
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return false;
        }
        let mut rect = RECT::default();
        if GetClientRect(hwnd, &mut rect).is_err()
            || rect.right <= rect.left
            || rect.bottom <= rect.top
        {
            return false;
        }
        let mut pt = POINT {
            x: rect.left + (rect.right - rect.left) / 2,
            y: rect.top + (rect.bottom - rect.top) / 2,
        };
        if !ClientToScreen(hwnd, &mut pt).as_bool() {
            return false;
        }
        let top = WindowFromPoint(pt);
        if top.0.is_null() {
            return false;
        }
        GetAncestor(top, GA_ROOT) == hwnd
    }
}

/// Pushes the newest engine preview frame into the Slint image, but only when
/// the engine published a new generation (frame or clear). Called from the
/// preview timer while the window is on screen; does nothing otherwise.
pub fn refresh_preview(window: &LibraryWindow, core: &AppCore) {
    let (seq, image) = {
        let mut state = core.engine.preview.lock().unwrap();
        let seq = state.seq;
        if seq == *PREVIEW_SEQ.lock().unwrap() {
            return;
        }
        // Tell the engine its frame was consumed so the next one is captured;
        // an unread frame stops further captures (no wasted engine work).
        state.unread = false;
        let image = state.frame.as_ref().map(|f| slint::Image::from_rgb8(f.rgb.clone()));
        (seq, image)
    };
    *PREVIEW_SEQ.lock().unwrap() = seq;
    match image {
        Some(img) => {
            window.set_preview_image(img);
            window.set_preview_ready(true);
        }
        None => {
            window.set_preview_image(slint::Image::default());
            window.set_preview_ready(false);
        }
    }
}

/// Physical pixel size of the live preview for a DPI scale: the fixed 960x540
/// logical stage one-to-one, capped at 1920x1080 with the ratio preserved.
pub fn preview_pixel_size(scale: f64) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let w = (960.0 * scale).round();
    let h = (540.0 * scale).round();
    let cap = (1920.0 / w).min(1080.0 / h).min(1.0);
    (((w * cap).round()).max(16.0) as u32, ((h * cap).round()).max(16.0) as u32)
}

pub fn focus_library(window: &LibraryWindow) {
    if let Some(hwnd) = hwnd_of(&window.window()) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

pub fn show_library(window: &LibraryWindow) {
    let _ = window.show();
    focus_library(window);
}

/// Centers the library window in the primary monitor's work area.
pub fn center_library(window: &LibraryWindow) {
    let Some(hwnd) = hwnd_of(&window.window()) else {
        return;
    };
    unsafe {
        let mut rect = windows::Win32::Foundation::RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return;
        }
        let mon = MonitorFromPoint(
            windows::Win32::Foundation::POINT { x: 0, y: 0 },
            MONITOR_DEFAULTTOPRIMARY,
        );
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return;
        }
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let x = mi.rcWork.left + ((mi.rcWork.right - mi.rcWork.left) - w) / 2;
        let y = mi.rcWork.top + ((mi.rcWork.bottom - mi.rcWork.top) - h) / 2;
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn pick_wallpaper_file(owner: Option<HWND>) -> Option<String> {
    let filter: Vec<u16> = "Videos & animations\0*.mp4;*.m4v;*.mov;*.mkv;*.wmv;*.avi;*.webm;*.gif\0Images\0*.png;*.jpg;*.jpeg;*.webp;*.bmp\0All files\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut buf = vec![0u16; 32768];
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.unwrap_or_default(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: w!("Add wallpaper"),
        Flags: OFN_EXPLORER
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_HIDEREADONLY
            | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    let ok = unsafe { GetOpenFileNameW(&mut ofn).as_bool() };
    if !ok {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    if len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn scene_index(scene: Scene) -> i32 {
    match scene {
        Scene::Mydesktop => 0,
        Scene::Aurora => 1,
        Scene::Grid => 2,
        Scene::Waves => 3,
        Scene::Stars => 4,
    }
}

fn scene_from_index(i: i32) -> Scene {
    match i {
        1 => Scene::Aurora,
        2 => Scene::Grid,
        3 => Scene::Waves,
        4 => Scene::Stars,
        _ => Scene::Mydesktop,
    }
}

fn taskbar_mode_index(mode: TaskbarMode) -> i32 {
    match mode {
        TaskbarMode::Off | TaskbarMode::Clear => 1,
        TaskbarMode::Blur => 2,
        TaskbarMode::Acrylic => 3,
        TaskbarMode::Opaque => 4,
    }
}

fn taskbar_mode_from_index(i: i32) -> TaskbarMode {
    match i {
        1 => TaskbarMode::Clear,
        2 => TaskbarMode::Blur,
        3 => TaskbarMode::Acrylic,
        4 => TaskbarMode::Opaque,
        _ => TaskbarMode::Off,
    }
}

fn island_mode_index(mode: IslandMode) -> i32 {
    match mode {
        IslandMode::Idle => 0,
        IslandMode::Timer => 1,
        IslandMode::Notice => 2,
    }
}

fn island_mode_from_index(i: i32) -> IslandMode {
    match i {
        1 => IslandMode::Timer,
        2 => IslandMode::Notice,
        _ => IslandMode::Idle,
    }
}

fn island_align_index(align: IslandAlign) -> i32 {
    match align {
        IslandAlign::Left => 0,
        IslandAlign::Center => 1,
        IslandAlign::Right => 2,
    }
}

fn island_align_from_index(i: i32) -> IslandAlign {
    match i {
        0 => IslandAlign::Left,
        2 => IslandAlign::Right,
        _ => IslandAlign::Center,
    }
}

fn profile_index(p: Profile) -> i32 {
    match p {
        Profile::Work => 0,
        Profile::Gaming => 1,
        Profile::Minimal => 2,
    }
}

fn profile_from_index(i: i32) -> Profile {
    match i {
        1 => Profile::Gaming,
        2 => Profile::Minimal,
        _ => Profile::Work,
    }
}

fn tint_index(tint: [u8; 3]) -> i32 {
    TASKBAR_TINTS
        .iter()
        .position(|t| t.0 == tint[0] && t.1 == tint[1] && t.2 == tint[2])
        .unwrap_or(0) as i32
}

pub fn create_library(core: Arc<AppCore>) -> anyhow::Result<LibraryWindow> {
    let window = LibraryWindow::new()?;
    // Fontique needs Slint's platform initialized, which LibraryWindow::new() does.
    crate::clock::init_fonts();

    let weak = window.as_weak();
    let c = core.clone();
    window.on_add_clicked(move || {
        let owner = weak.upgrade().and_then(|w| hwnd_of(&w.window()));
        if let Some(path) = pick_wallpaper_file(owner) {
            c.add_wallpaper(path);
        }
    });

    let c = core.clone();
    window.on_select(move |path| c.select_wallpaper(path.as_str()));
    let c = core.clone();
    window.on_remove(move |path| c.remove_wallpaper(path.as_str()));
    let c = core.clone();
    window.on_fit_changed(move |index| {
        if let Some(fit) = usize::try_from(index).ok().and_then(|i| Fit::ALL.get(i)) {
            c.set_fit(*fit);
        }
    });
    let c = core.clone();
    window.on_scene_chosen(move |i| c.set_scene(scene_from_index(i)));
    let c = core.clone();
    window.on_speed_changed(move |v| c.set_scene_speed(v));
    let c = core.clone();
    window.on_blur_changed(move |v| c.set_scene_blur(v.round() as i32));
    let c = core.clone();
    window.on_frame_chosen(move |fps| {
        if FRAME_LIMITS.contains(&fps) {
            c.set_frame_limit(fps);
        }
    });

    let c = core.clone();
    window.on_module_wallpaper_toggled(move |on| c.set_module_wallpaper(on));
    let c = core.clone();
    window.on_module_taskbar_toggled(move |on| c.set_module_taskbar(on));
    let c = core.clone();
    window.on_module_widgets_toggled(move |on| c.set_module_widgets(on));
    let c = core.clone();
    window.on_island_toggled(move |on| c.set_island_enabled(on));

    let c = core.clone();
    window.on_taskbar_mode_chosen(move |i| {
        let mode = taskbar_mode_from_index(i);
        if mode != TaskbarMode::Off {
            c.set_taskbar_mode(mode);
        }
    });
    let c = core.clone();
    window.on_taskbar_opacity_changed(move |v| c.set_taskbar_opacity(v.round() as i32));
    let c = core.clone();
    window.on_taskbar_tint_chosen(move |i| {
        if let Some(t) = usize::try_from(i).ok().and_then(|i| TASKBAR_TINTS.get(i)) {
            c.set_taskbar_tint([t.0, t.1, t.2]);
        }
    });
    let c = core.clone();
    window.on_taskbar_floating_toggled(move |on| c.set_taskbar_floating(on));
    let c = core.clone();
    window.on_taskbar_border_toggled(move |on| c.set_taskbar_border(on));

    let c = core.clone();
    window.on_island_mode_chosen(move |i| c.set_island_mode(island_mode_from_index(i)));
    let c = core.clone();
    window.on_island_align_chosen(move |i| c.set_island_align(island_align_from_index(i)));
    let c = core.clone();
    window.on_island_offset_changed(move |v| c.set_island_offset(v.round() as i32));
    let c = core.clone();
    window.on_island_cycle_clicked(move || c.cycle_island_mode(false));

    let c = core.clone();
    window.on_widget_clock_toggled(move |on| c.set_widget_clock(on));
    let c = core.clone();
    window.on_widget_telemetry_toggled(move |on| c.set_widget_telemetry(on));
    let c = core.clone();
    window.on_widget_weather_toggled(move |on| c.set_widget_weather(on));
    let c = core.clone();
    window.on_widget_visualizer_toggled(move |on| c.set_widget_visualizer(on));
    let c = core.clone();
    window.on_widget_opacity_changed(move |v| c.set_widget_opacity(v.round() as i32));

    let c = core.clone();
    window.on_profile_chosen(move |i| c.set_profile(profile_from_index(i)));
    let c = core.clone();
    window.on_cycle_profile_clicked(move || c.cycle_profile());
    let c = core.clone();
    window.on_engine_master_clicked(move || {
        let paused = c.settings.lock().unwrap().paused;
        c.set_paused(!paused);
    });
    let c = core.clone();
    window.on_reset_clicked(move || c.reset_to_work());

    let c = core.clone();
    window.on_clock_toggled(move |on| c.set_clock_enabled(on));
    let c = core.clone();
    window.on_clock_moved(move |x, y| {
        // A drag released outside the window can leave TouchArea pressed; only
        // accept moves while the physical left button is actually down.
        if unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000 == 0 {
            return;
        }
        c.set_clock_position(x.round() as i32, y.round() as i32);
    });
    let c = core.clone();
    window.on_clock_scale_changed(move |v| c.set_clock_scale(v.round() as i32));
    let c = core.clone();
    window.on_clock_24h_toggled(move |on| c.set_clock_24h(on));
    let c = core.clone();
    window.on_clock_dateformat_changed(move |i| {
        if let Ok(index) = usize::try_from(i) {
            c.set_clock_date_format(index);
        }
    });

    let c = core.clone();
    window.on_autostart_toggled(move |on| c.set_autostart(on));
    let c = core.clone();
    window.on_pause_on_fullscreen_toggled(move |on| c.set_pause_on_fullscreen(on));

    let weak = window.as_weak();
    window.on_jump_tab(move |tab| {
        if let Some(w) = weak.upgrade() {
            w.set_tab(tab.clamp(0, 5));
        }
    });

    let weak = window.as_weak();
    window.on_minimize_clicked(move || {
        if let Some(hwnd) = weak.upgrade().and_then(|w| hwnd_of(&w.window())) {
            unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
    });
    let weak = window.as_weak();
    window.on_close_clicked(move || {
        if let Some(w) = weak.upgrade() {
            let _ = w.hide();
        }
    });

    Ok(window)
}

fn rows_equal(current: &ModelRc<WallpaperRow>, desired: &[WallpaperRow]) -> bool {
    current.row_count() == desired.len()
        && current.iter().zip(desired).all(|(a, b)| {
            a.path == b.path && a.name == b.name && a.active == b.active
        })
}

fn set_str(current: SharedString, next: String, set: impl FnOnce(SharedString)) {
    if current.as_str() != next {
        set(SharedString::from(next));
    }
}

fn set_f32(current: f32, next: f32, set: impl FnOnce(f32)) {
    if (current - next).abs() > 0.001 {
        set(next);
    }
}

fn set_i32(current: i32, next: i32, set: impl FnOnce(i32)) {
    if current != next {
        set(next);
    }
}

fn set_bool(current: bool, next: bool, set: impl FnOnce(bool)) {
    if current != next {
        set(next);
    }
}

/// Pushes the latest settings/engine state into the window. Only touches
/// properties that actually changed so idle UI does not re-render every tick.
pub fn refresh_library(window: &LibraryWindow, core: &AppCore) {
    let settings = core.settings.lock().unwrap().clone();
    let status = core.engine.status.lock().unwrap().clone();

    // ---- Wallpaper library ----
    let rows: Vec<WallpaperRow> = settings
        .library
        .iter()
        .map(|p| WallpaperRow {
            path: SharedString::from(p.as_str()),
            name: SharedString::from(display_name(p)),
            active: settings
                .active
                .as_deref()
                .is_some_and(|a| a.eq_ignore_ascii_case(p)),
        })
        .collect();
    if !rows_equal(&window.get_rows(), &rows) {
        window.set_rows(ModelRc::new(VecModel::from(rows)));
    }

    let active_name = settings
        .active
        .as_deref()
        .map(display_name)
        .unwrap_or_else(|| "None".to_string());
    set_str(window.get_active_name(), active_name, |v| window.set_active_name(v));

    let (status_text, is_error) = match &status {
        EngineStatus::Stopped => ("No wallpaper playing".to_string(), false),
        EngineStatus::Playing(p) => (format!("Playing {}", display_name(p)), false),
        EngineStatus::Scene(_) => ("Procedural scene".to_string(), false),
        EngineStatus::Paused(p) => (format!("Paused {}", display_name(p)), false),
        EngineStatus::Error(e) => (format!("Error: {e}"), true),
    };
    set_str(window.get_status(), status_text, |v| window.set_status(v));
    set_bool(window.get_status_error(), is_error, |v| window.set_status_error(v));

    // ---- Settings snapshot ----
    let fit_index = Fit::ALL.iter().position(|f| *f == settings.fit).unwrap_or(0) as i32;
    set_i32(window.get_fit_index(), fit_index, |v| window.set_fit_index(v));
    set_bool(window.get_paused(), settings.paused, |v| window.set_paused(v));
    set_bool(window.get_autostart(), settings.autostart, |v| window.set_autostart(v));
    set_bool(
        window.get_pause_on_fullscreen(),
        settings.pause_on_fullscreen,
        |v| window.set_pause_on_fullscreen(v),
    );
    set_bool(
        window.get_module_wallpaper(),
        settings.module_wallpaper,
        |v| window.set_module_wallpaper(v),
    );
    set_bool(
        window.get_module_taskbar(),
        settings.module_taskbar,
        |v| window.set_module_taskbar(v),
    );
    set_bool(
        window.get_module_widgets(),
        settings.module_widgets,
        |v| window.set_module_widgets(v),
    );
    set_bool(
        window.get_island_enabled(),
        settings.island_enabled,
        |v| window.set_island_enabled(v),
    );

    set_i32(window.get_scene_index(), scene_index(settings.scene), |v| window.set_scene_index(v));
    set_f32(window.get_scene_speed(), settings.scene_speed, |v| window.set_scene_speed(v));
    set_i32(window.get_scene_blur(), settings.scene_blur, |v| window.set_scene_blur(v));
    set_i32(window.get_frame_limit(), settings.frame_limit, |v| window.set_frame_limit(v));

    set_i32(
        window.get_taskbar_mode(),
        taskbar_mode_index(settings.taskbar),
        |v| window.set_taskbar_mode(v),
    );
    set_i32(
        window.get_taskbar_opacity(),
        settings.taskbar_opacity,
        |v| window.set_taskbar_opacity(v),
    );
    set_i32(
        window.get_taskbar_tint_index(),
        tint_index(settings.taskbar_tint),
        |v| window.set_taskbar_tint_index(v),
    );
    set_bool(
        window.get_taskbar_floating(),
        settings.taskbar_floating,
        |v| window.set_taskbar_floating(v),
    );
    set_bool(
        window.get_taskbar_border(),
        settings.taskbar_border,
        |v| window.set_taskbar_border(v),
    );

    set_i32(
        window.get_island_mode(),
        island_mode_index(settings.island_mode),
        |v| window.set_island_mode(v),
    );
    set_i32(
        window.get_island_align(),
        island_align_index(settings.island_align),
        |v| window.set_island_align(v),
    );
    set_i32(
        window.get_island_offset(),
        settings.island_offset,
        |v| window.set_island_offset(v),
    );

    set_bool(window.get_widget_clock(), settings.widget_clock, |v| window.set_widget_clock(v));
    set_bool(
        window.get_widget_telemetry(),
        settings.widget_telemetry,
        |v| window.set_widget_telemetry(v),
    );
    set_bool(
        window.get_widget_weather(),
        settings.widget_weather,
        |v| window.set_widget_weather(v),
    );
    set_bool(
        window.get_widget_visualizer(),
        settings.widget_visualizer,
        |v| window.set_widget_visualizer(v),
    );
    set_i32(
        window.get_widget_opacity(),
        settings.widget_opacity,
        |v| window.set_widget_opacity(v),
    );
    set_i32(
        window.get_profile_index(),
        profile_index(settings.profile),
        |v| window.set_profile_index(v),
    );

    // ---- Desktop clock ----
    set_bool(window.get_clock_enabled(), settings.clock_enabled, |v| window.set_clock_enabled(v));
    set_bool(window.get_clock_24h(), settings.clock_24h, |v| window.set_clock_24h(v));
    let date_index = CLOCK_DATE_FORMATS
        .iter()
        .position(|f| *f == settings.clock_date_format)
        .unwrap_or(0) as i32;
    set_i32(
        window.get_clock_dateformat_index(),
        date_index,
        |v| window.set_clock_dateformat_index(v),
    );
    set_f32(window.get_clock_x(), settings.clock_x as f32, |v| window.set_clock_x(v));
    set_f32(window.get_clock_y(), settings.clock_y as f32, |v| window.set_clock_y(v));
    set_f32(
        window.get_clock_scale(),
        settings.clock_scale as f32,
        |v| window.set_clock_scale(v),
    );

    let (_, _, work_w, work_h) = crate::island::primary_work_area();
    set_f32(window.get_work_width(), work_w as f32, |v| window.set_work_width(v));
    set_f32(window.get_work_height(), work_h as f32, |v| window.set_work_height(v));
    let dpi = window.window().scale_factor();
    set_f32(window.get_dpi_scale(), dpi, |v| window.set_dpi_scale(v));
    let (day, date, time) =
        crate::clock::preview_text(settings.clock_24h, &settings.clock_date_format);
    set_f32(
        window.get_clock_half_w(),
        crate::clock::content_half_w(&day) as f32,
        |v| window.set_clock_half_w(v),
    );
    set_f32(
        window.get_clock_half_h(),
        crate::clock::content_half_h() as f32,
        |v| window.set_clock_half_h(v),
    );
    set_str(window.get_clock_day(), day, |v| window.set_clock_day(v));
    set_str(window.get_clock_date(), date, |v| window.set_clock_date(v));
    set_str(window.get_clock_time(), time, |v| window.set_clock_time(v));
    set_str(
        window.get_clock_day_font(),
        crate::clock::day_font().to_string(),
        |v| window.set_clock_day_font(v),
    );

    // ---- Telemetry (1 Hz sampling; chart pushes every 5 s while not paused) ----
    let now = Instant::now();
    core.sample_telemetry(now);
    let perf = *core.engine.perf.lock().unwrap();
    let (ram_mb, cpu_pct, sys_cpu_pct, gpu, samples) = {
        let tel = core.telemetry.lock().unwrap();
        (
            tel.ram_mb,
            tel.cpu_pct,
            tel.sys_cpu_pct,
            tel.gpu.clone(),
            tel.history.samples().to_vec(),
        )
    };

    let ram_text = format!("{ram_mb:.0} MB");
    let cpu_text = format!("{cpu_pct:.1}%");
    let gpu_nav = gpu
        .util_pct
        .map(|v| format!("{v:.0}%"))
        .unwrap_or_else(|| "—".to_string());
    set_str(window.get_navbar_ram(), ram_text.clone(), |v| window.set_navbar_ram(v));
    set_str(window.get_navbar_cpu(), cpu_text.clone(), |v| window.set_navbar_cpu(v));
    set_str(window.get_navbar_gpu(), gpu_nav.clone(), |v| window.set_navbar_gpu(v));
    set_str(window.get_mem_card(), ram_text, |v| window.set_mem_card(v));
    set_str(
        window.get_cpu_card(),
        format!("{sys_cpu_pct:.1}%"),
        |v| window.set_cpu_card(v),
    );

    // Perf pill: fps/ms are "—" unless the engine reports real procedural frames.
    let live = perf.procedural && !perf.paused;
    let fps_text = if live { format!("{:.0}", perf.fps) } else { "—".to_string() };
    let ms_text = if live { format!("{:.1}", perf.frame_ms) } else { "—".to_string() };
    let gpu_pill = match (gpu.util_pct, gpu.temp_c) {
        (Some(u), Some(t)) => format!("{u:.0}% {t:.0}°C"),
        (Some(u), None) => format!("{u:.0}%"),
        _ => "—".to_string(),
    };
    let perf_text = format!(
        "{fps_text} fps · {ms_text} ms · gpu {gpu_pill} · cpu {sys_cpu_pct:.0}%"
    );
    set_str(window.get_perf_text(), perf_text, |v| window.set_perf_text(v));
    set_bool(
        window.get_perf_visible(),
        settings.module_widgets || settings.scene == Scene::Mydesktop,
        |v| window.set_perf_visible(v),
    );

    // Chart geometry (fixed 600x150 viewbox scaled into the plot area).
    let ram_bounds = crate::telemetry::nice_bounds(
        samples.iter().map(|s| s.ram_mb).fold(f64::MAX, f64::min).min(f64::MAX),
        samples.iter().map(|s| s.ram_mb).fold(0.0, f64::max),
    );
    let cpu_bounds = crate::telemetry::nice_bounds(
        samples.iter().map(|s| s.cpu_pct).fold(f64::MAX, f64::min).min(f64::MAX),
        samples.iter().map(|s| s.cpu_pct).fold(0.0, f64::max),
    );
    let ram_bounds = if samples.is_empty() { (0.0, 100.0) } else { ram_bounds };
    let cpu_bounds = if samples.is_empty() { (0.0, 100.0) } else { cpu_bounds };
    let chart = crate::telemetry::chart_geometry(&samples, ram_bounds, cpu_bounds, 600.0, 150.0);
    set_str(window.get_ram_line(), chart.ram_line, |v| window.set_ram_line(v));
    set_str(window.get_ram_fill(), chart.ram_fill, |v| window.set_ram_fill(v));
    set_str(window.get_cpu_dash(), chart.cpu_dash, |v| window.set_cpu_dash(v));
    let ram_y: Vec<f32> = chart.ram_ticks.iter().map(|(y, _)| *y).collect();
    let ram_t: Vec<SharedString> = chart
        .ram_ticks
        .iter()
        .map(|(_, t)| SharedString::from(t.as_str()))
        .collect();
    let cpu_y: Vec<f32> = chart.cpu_ticks.iter().map(|(y, _)| *y).collect();
    let cpu_t: Vec<SharedString> = chart
        .cpu_ticks
        .iter()
        .map(|(_, t)| SharedString::from(t.as_str()))
        .collect();
    let same_f32 = |m: &ModelRc<f32>, want: &[f32]| {
        m.row_count() == want.len() && m.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.01)
    };
    let same_str = |m: &ModelRc<SharedString>, want: &[SharedString]| {
        m.row_count() == want.len() && m.iter().zip(want).all(|(a, b)| a == *b)
    };
    if !same_f32(&window.get_ram_tick_y(), &ram_y) {
        window.set_ram_tick_y(ModelRc::new(VecModel::from(ram_y)));
    }
    if !same_str(&window.get_ram_tick_text(), &ram_t) {
        window.set_ram_tick_text(ModelRc::new(VecModel::from(ram_t)));
    }
    if !same_f32(&window.get_cpu_tick_y(), &cpu_y) {
        window.set_cpu_tick_y(ModelRc::new(VecModel::from(cpu_y)));
    }
    if !same_str(&window.get_cpu_tick_text(), &cpu_t) {
        window.set_cpu_tick_text(ModelRc::new(VecModel::from(cpu_t)));
    }

    // ---- Widgets preview ----
    let now_sys: SYSTEMTIME = unsafe { GetLocalTime() };
    let (w_clock1, w_clock2) = crate::widgets::clock_lines(&now_sys);
    set_str(window.get_widget_clock_line1(), w_clock1, |v| window.set_widget_clock_line1(v));
    set_str(window.get_widget_clock_line2(), w_clock2, |v| window.set_widget_clock_line2(v));
    set_str(
        window.get_widget_cpu(),
        format!("{sys_cpu_pct:.0}%"),
        |v| window.set_widget_cpu(v),
    );
    set_str(
        window.get_widget_ram(),
        format!("{ram_mb:.0} MB"),
        |v| window.set_widget_ram(v),
    );
    let (w_temp, w_line) = match &*core.weather.lock().unwrap() {
        crate::weather::WeatherState::Ready { temp_c, city, desc, .. } => {
            (format!("{temp_c:.0}°C"), format!("{city} · {desc}"))
        }
        crate::weather::WeatherState::Loading => ("—".to_string(), "Weather".to_string()),
        crate::weather::WeatherState::Unavailable => {
            ("—".to_string(), "Weather unavailable".to_string())
        }
        crate::weather::WeatherState::Disabled => ("—".to_string(), "Weather".to_string()),
    };
    set_str(window.get_widget_temp(), w_temp, |v| window.set_widget_temp(v));
    set_str(
        window.get_widget_weather_line(),
        w_line,
        |v| window.set_widget_weather_line(v),
    );
    let bars = *core.visualizer.lock().unwrap();
    let cur_bars: Vec<f32> = window.get_widget_bars().iter().collect();
    if cur_bars.len() != 5 || cur_bars.iter().zip(bars.iter()).any(|(a, b)| (a - b).abs() > 0.001) {
        window.set_widget_bars(ModelRc::new(VecModel::from(bars.to_vec())));
    }

    // ---- Island preview ----
    let timer = core.island_timer_secs.load(std::sync::atomic::Ordering::Relaxed);
    set_str(
        window.get_island_timer(),
        crate::island::countdown_text(timer),
        |v| window.set_island_timer(v),
    );
    let (title, detail) = core.activity.lock().unwrap().clone();
    set_str(window.get_notice_title(), title, |v| window.set_notice_title(v));
    set_str(window.get_notice_detail(), detail, |v| window.set_notice_detail(v));

    // ---- Toast ----
    let toast = core.toast_text(now).unwrap_or_default();
    set_str(window.get_toast_text(), toast, |v| window.set_toast_text(v));

    // ---- My Desktop preview image (one-shot, only while the window is visible) ----
    // Videos/GIFs use the Windows shell thumbnail; stills use the `image` crate.
    // Loaded once per active-path change and kept in memory; no timer, no engine work.
    let active = settings.active.clone();
    let mut last = PREVIEW_PATH.lock().unwrap();
    if *last != active {
        *last = active.clone();
        match active.as_deref().and_then(crate::preview::load) {
            Some(img) => {
                window.set_still_image(img);
                window.set_still_image_ready(true);
            }
            None => {
                window.set_still_image(slint::Image::default());
                window.set_still_image_ready(false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_pixel_size_matches_stage_and_caps_at_1080p() {
        assert_eq!(preview_pixel_size(1.0), (960, 540));
        assert_eq!(preview_pixel_size(1.25), (1200, 675));
        assert_eq!(preview_pixel_size(1.5), (1440, 810));
        assert_eq!(preview_pixel_size(2.0), (1920, 1080));
        assert_eq!(preview_pixel_size(2.25), (1920, 1080));
        assert_eq!(preview_pixel_size(3.0), (1920, 1080));
        assert_eq!(preview_pixel_size(1.1), (1056, 594));
    }
}
