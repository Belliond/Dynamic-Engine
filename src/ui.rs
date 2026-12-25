//! Library window: Slint callbacks and periodic state -> UI refresh.

use crate::app::{display_name, AppCore};
use crate::config::{Fit, CLOCK_DATE_FORMATS};
use crate::wallpaper::EngineStatus;
use crate::{LibraryWindow, WallpaperRow};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::sync::Arc;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, SetForegroundWindow, SetWindowPos, ShowWindow, SWP_NOACTIVATE, SWP_NOSIZE,
    SWP_NOZORDER, SW_RESTORE,
};

pub fn hwnd_of(window: &slint::Window) -> Option<HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = window.window_handle();
    let raw = handle.window_handle().ok()?;
    match raw.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut std::ffi::c_void)),
        _ => None,
    }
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
        let mon = MonitorFromPoint(windows::Win32::Foundation::POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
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
    window.on_pause_toggled(move |paused| c.set_paused(paused));
    let c = core.clone();
    window.on_island_toggled(move |enabled| c.set_island_enabled(enabled));
    let c = core.clone();
    window.on_autostart_toggled(move |enabled| c.set_autostart(enabled));
    let c = core.clone();
    window.on_clock_toggled(move |enabled| c.set_clock_enabled(enabled));
    let c = core.clone();
    window.on_clock_moved(move |x, y| c.set_clock_position(x.round() as i32, y.round() as i32));
    let c = core.clone();
    window.on_clock_scale_changed(move |value| c.set_clock_scale(value.round() as i32));
    let c = core.clone();
    window.on_clock_24h_toggled(move |enabled| c.set_clock_24h(enabled));
    let c = core;
    window.on_clock_dateformat_changed(move |index| {
        if let Ok(index) = usize::try_from(index) {
            c.set_clock_date_format(index);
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

/// Pushes the latest settings/engine state into the window. Only touches
/// properties that actually changed so idle UI does not re-render every tick.
pub fn refresh_library(window: &LibraryWindow, core: &AppCore) {
    let settings = core.settings.lock().unwrap().clone();
    let status = core.engine.status.lock().unwrap().clone();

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
    if window.get_active_name().as_str() != active_name {
        window.set_active_name(SharedString::from(active_name));
    }

    let (status_text, is_error) = match &status {
        EngineStatus::Stopped => ("No wallpaper playing".to_string(), false),
        EngineStatus::Playing(p) => (format!("Playing {}", display_name(p)), false),
        EngineStatus::Scene(_) => ("Procedural scene".to_string(), false),
        EngineStatus::Paused(p) => (format!("Paused {}", display_name(p)), false),
        EngineStatus::Error(e) => (format!("Error: {e}"), true),
    };
    if window.get_status().as_str() != status_text {
        window.set_status(SharedString::from(status_text));
    }
    if window.get_status_error() != is_error {
        window.set_status_error(is_error);
    }

    let ram = format!("{:.0} MB", crate::wallpaper::current_ram_mb());
    if window.get_ram_text().as_str() != ram {
        window.set_ram_text(SharedString::from(ram));
    }

    let fit_index = Fit::ALL.iter().position(|f| *f == settings.fit).unwrap_or(0) as i32;
    if window.get_fit_index() != fit_index {
        window.set_fit_index(fit_index);
    }
    if window.get_paused() != settings.paused {
        window.set_paused(settings.paused);
    }
    if window.get_island_enabled() != settings.island_enabled {
        window.set_island_enabled(settings.island_enabled);
    }
    if window.get_autostart() != settings.autostart {
        window.set_autostart(settings.autostart);
    }
    if window.get_clock_enabled() != settings.clock_enabled {
        window.set_clock_enabled(settings.clock_enabled);
    }
    if window.get_clock_24h() != settings.clock_24h {
        window.set_clock_24h(settings.clock_24h);
    }
    let date_index = CLOCK_DATE_FORMATS
        .iter()
        .position(|f| *f == settings.clock_date_format)
        .unwrap_or(0) as i32;
    if window.get_clock_dateformat_index() != date_index {
        window.set_clock_dateformat_index(date_index);
    }
    if (window.get_clock_x() - settings.clock_x as f32).abs() > 0.01 {
        window.set_clock_x(settings.clock_x as f32);
    }
    if (window.get_clock_y() - settings.clock_y as f32).abs() > 0.01 {
        window.set_clock_y(settings.clock_y as f32);
    }
    if (window.get_clock_scale() - settings.clock_scale as f32).abs() > 0.01 {
        window.set_clock_scale(settings.clock_scale as f32);
    }

    // Desktop preview: work area in physical pixels and the clock's live text.
    let (_, _, work_w, work_h) = crate::island::primary_work_area();
    if (window.get_work_width() - work_w as f32).abs() > 0.5 {
        window.set_work_width(work_w as f32);
    }
    if (window.get_work_height() - work_h as f32).abs() > 0.5 {
        window.set_work_height(work_h as f32);
    }
    let dpi = window.window().scale_factor();
    if (window.get_dpi_scale() - dpi).abs() > 0.001 {
        window.set_dpi_scale(dpi);
    }
    let (day, date, time) = crate::clock::preview_text(settings.clock_24h, &settings.clock_date_format);
    if window.get_clock_day().as_str() != day {
        window.set_clock_day(SharedString::from(day));
    }
    if window.get_clock_date().as_str() != date {
        window.set_clock_date(SharedString::from(date));
    }
    if window.get_clock_time().as_str() != time {
        window.set_clock_time(SharedString::from(time));
    }
    let font = crate::clock::day_font();
    if window.get_clock_day_font().as_str() != font {
        window.set_clock_day_font(SharedString::from(font));
    }
}
