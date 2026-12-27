//! Mond-style desktop clock. A click-through Slint window parented into the same
//! desktop shell layer as the wallpaper, so it sits behind the desktop icons and
//! below normal windows. Slint's software renderer is opaque on Windows, so the
//! black window background is keyed out with a layered-window color key.

use crate::app::AppCore;
use crate::config::{CLOCK_DATE_FORMATS, CLOCK_SCALE_MAX, CLOCK_SCALE_MIN};
use crate::wallpaper::desktop::{self, Host};
use crate::ClockWindow;
use slint::{ComponentHandle, SharedString, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, SYSTEMTIME};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::*;

// Mirrored in ui/clock.slint.
const WIDTH: f32 = 1100.0;
const HEIGHT: f32 = 310.0;
const TIMER_MS: u64 = 200;
const KEY_COLOR: u32 = 0x000000;

// Visible text stack inside the 1100x310 canvas has big transparent padding.
// Clamping against the content extent (not the canvas) lets the text itself be
// dragged flush with the work-area edges. Widths are HarfBuzz-shaped advances
// of the embedded fonts at 110px (day line always widest; date/time max ~302px).
const DAY_LETTER_SPACING: f32 = 8.0;
const DAY_ADVANCE_ANURATI: [f32; 7] = [
    464.97, 522.72, 499.07, 724.57, 556.27, 395.01, 586.74,
];
const DAY_ADVANCE_QUICKSAND: [f32; 7] = [
    433.29, 463.65, 484.22, 663.96, 575.96, 376.86, 561.66,
];
// (110*1.2 + 30*1.25 + 36*1.25 + 2*2) / 2 with a small safety margin.
const CONTENT_HALF_H: f32 = 112.0;
const CONTENT_MARGIN: f32 = 2.0;

/// Half-width of the visible text stack in base canvas units (for the current day).
pub(crate) fn content_half_w(day: &str) -> f32 {
    let advances = if day_font() == "Anurati" {
        &DAY_ADVANCE_ANURATI
    } else {
        &DAY_ADVANCE_QUICKSAND
    };
    let idx = DAY_NAMES.iter().position(|d| *d == day).unwrap_or(0);
    let glyphs = DAY_NAMES[idx].chars().count() as f32;
    (advances[idx] + DAY_LETTER_SPACING * (glyphs - 1.0)) / 2.0 + CONTENT_MARGIN
}

/// Half-height of the visible text stack in base canvas units.
pub(crate) fn content_half_h() -> f32 {
    CONTENT_HALF_H
}

const DAY_NAMES: [&str; 7] = [
    "SUNDAY",
    "MONDAY",
    "TUESDAY",
    "WEDNESDAY",
    "THURSDAY",
    "FRIDAY",
    "SATURDAY",
];
const MONTH_NAMES: [&str; 12] = [
    "JANUARY",
    "FEBRUARY",
    "MARCH",
    "APRIL",
    "MAY",
    "JUNE",
    "JULY",
    "AUGUST",
    "SEPTEMBER",
    "OCTOBER",
    "NOVEMBER",
    "DECEMBER",
];

fn format_date(t: &SYSTEMTIME, fmt: &str) -> String {
    let day = t.wDay.clamp(1, 31);
    let month = MONTH_NAMES[(t.wMonth.clamp(1, 12) - 1) as usize];
    let mut out = String::new();
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('d') => out.push_str(&format!("{day:02}")),
            Some('b') => out.push_str(&month[..3]),
            Some('B') => out.push_str(month),
            Some('Y') => out.push_str(&format!("{:04}", t.wYear)),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

fn format_time(t: &SYSTEMTIME, hour24: bool) -> String {
    if hour24 {
        format!("- {:02}:{:02} -", t.wHour, t.wMinute)
    } else {
        let hour = t.wHour % 12;
        let hour = if hour == 0 { 12 } else { hour };
        let suffix = if t.wHour < 12 { "AM" } else { "PM" };
        format!("- {hour:02}:{:02} {suffix} -", t.wMinute)
    }
}

fn format_clock(t: &SYSTEMTIME, hour24: bool, date_fmt: &str) -> (String, String, String) {
    let day = DAY_NAMES[(t.wDayOfWeek as usize) % 7].to_string();
    (day, format_date(t, date_fmt), format_time(t, hour24))
}

/// Registers Anurati at runtime when present next to the exe, in `fonts/` or in
/// `%APPDATA%\DynamicEngine\fonts`. Returns whether the family is available.
/// Quicksand is embedded at compile time by ui/clock.slint.
fn register_fonts() -> bool {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in ["Anurati-Regular.otf", "Anurati-Regular.ttf"] {
                candidates.push(dir.join(name));
                candidates.push(dir.join("fonts").join(name));
            }
        }
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let dir = std::path::PathBuf::from(appdata)
            .join("DynamicEngine")
            .join("fonts");
        for name in ["Anurati-Regular.otf", "Anurati-Regular.ttf"] {
            candidates.push(dir.join(name));
        }
    }
    let mut collection = slint::fontique_012::shared_collection();
    for path in candidates {
        if let Ok(bytes) = std::fs::read(&path) {
            let blob = slint::fontique_012::fontique::Blob::new(Arc::new(bytes));
            let _ = collection.register_fonts(blob, None);
            break;
        }
    }
    collection.family_id("Anurati").is_some()
}

static DAY_FONT: OnceLock<&'static str> = OnceLock::new();

/// Loads user-supplied fonts. Must run after Slint has created a window.
pub(crate) fn init_fonts() {
    let font = if register_fonts() { "Anurati" } else { "Quicksand" };
    let _ = DAY_FONT.set(font);
}

pub(crate) fn day_font() -> &'static str {
    DAY_FONT.get().copied().unwrap_or("Quicksand")
}

/// Current date/time texts for the settings preview.
pub(crate) fn preview_text(hour24: bool, date_fmt: &str) -> (String, String, String) {
    let fmt = if CLOCK_DATE_FORMATS.contains(&date_fmt) {
        date_fmt
    } else {
        CLOCK_DATE_FORMATS[0]
    };
    format_clock(&unsafe { GetLocalTime() }, hour24, fmt)
}

#[derive(Default)]
struct Applied {
    day: String,
    date: String,
    time: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: f32,
    positioned: bool,
}

struct ClockCtx {
    core: Arc<AppCore>,
    window: RefCell<Option<ClockWindow>>,
    hwnd: Cell<isize>,
    host: RefCell<Option<Host>>,
    visible: Cell<bool>,
    applied: RefCell<Applied>,
}

impl ClockCtx {
    fn new(core: Arc<AppCore>) -> Self {
        Self {
            core,
            window: RefCell::new(None),
            hwnd: Cell::new(0),
            host: RefCell::new(None),
            visible: Cell::new(false),
            applied: RefCell::new(Applied::default()),
        }
    }

    fn native_hwnd(&self) -> HWND {
        HWND(self.hwnd.get() as *mut c_void)
    }

    /// Builds a fresh Slint window with its HWND created hidden by the event loop
    /// until `tick` parents it to the desktop host and shows it.
    fn new_window() -> anyhow::Result<ClockWindow> {
        let parent = desktop::find_host().ok().map(|h| h.hwnd);
        desktop::with_slint_parent(parent, || {
            let window = ClockWindow::new()?;
            window.set_day_font(SharedString::from(day_font()));
            // Create as a child of the desktop host right away; show then hide
            // before the event loop so winit creates the HWND without presenting it.
            window.show()?;
            window.hide()?;
            Ok(window)
        })
    }

    fn ensure_window(&self) -> bool {
        let dead = self.hwnd.get() != 0
            && !unsafe { IsWindow(Some(HWND(self.hwnd.get() as *mut c_void))).as_bool() };
        if !dead && self.window.borrow().is_some() {
            return true;
        }
        if dead {
            // Explorer restarted and destroyed the parented child: rebuild the Slint
            // window and attach it to the new desktop host on this tick.
            eprintln!("Dynamic Engine: desktop host restarted, recreating clock window");
        }
        *self.window.borrow_mut() = None;
        self.hwnd.set(0);
        *self.host.borrow_mut() = None;
        self.visible.set(false);
        *self.applied.borrow_mut() = Applied::default();
        match Self::new_window() {
            Ok(w) => {
                *self.window.borrow_mut() = Some(w);
                true
            }
            Err(e) => {
                eprintln!("Dynamic Engine: clock window recreate failed: {e}");
                false
            }
        }
    }

    fn tick_once(&self) {
        if !self.ensure_window() {
            return;
        }
        let window = self.window.borrow();
        if let Some(window) = window.as_ref() {
            self.tick(window);
        }
    }

    fn ensure_attached(&self, window: &ClockWindow) -> bool {
        let Some(hwnd) = crate::ui::hwnd_of(&window.window()) else {
            return false;
        };
        if self.hwnd.get() == hwnd.0 as isize && self.host.borrow().is_some() {
            // winit re-syncs its flags after the first show and strips our layered
            // styles; re-apply them and re-show/reposition.
            if desktop::keep_child_layered(hwnd) {
                self.applied.borrow_mut().positioned = false;
            }
            return true;
        }
        let Ok(host) = desktop::find_host() else {
            return false;
        };
        // Let Slint render and apply its own styles while the HWND is still hidden;
        // the child/layered styles below then win and the first real show is final.
        if !window.window().is_visible() {
            let _ = window.show();
        }
        unsafe {
            // Hide before restyling/reparenting: a visible conversion keeps a stale
            // classic title-bar frame on the child window.
            let _ = ShowWindow(hwnd, SW_HIDE);
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            let new_style = (style
                & !(WS_POPUP.0 as isize
                    | WS_CAPTION.0 as isize
                    | WS_THICKFRAME.0 as isize
                    | WS_MINIMIZEBOX.0 as isize
                    | WS_MAXIMIZEBOX.0 as isize
                    | WS_SYSMENU.0 as isize))
                | WS_CHILD.0 as isize
                | WS_CLIPSIBLINGS.0 as isize;
            SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let new_ex = (ex
                | WS_EX_TRANSPARENT.0 as isize
                | WS_EX_NOACTIVATE.0 as isize
                | WS_EX_TOOLWINDOW.0 as isize
                | WS_EX_LAYERED.0 as isize)
                & !(WS_EX_APPWINDOW.0 as isize);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
            // SetParent returns NULL when the old parent was the desktop, which is not an error.
            let _ = SetParent(hwnd, Some(host.hwnd));
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(KEY_COLOR), 255, LWA_COLORKEY);
        }
        self.hwnd.set(hwnd.0 as isize);
        *self.host.borrow_mut() = Some(host);
        self.applied.borrow_mut().positioned = false;
        true
    }

    fn tick(&self, window: &ClockWindow) {
        let (enabled, clock_x, clock_y, scale_percent, hour24, date_fmt) = {
            let s = self.core.settings.lock().unwrap();
            (
                s.clock_enabled,
                s.clock_x,
                s.clock_y,
                s.clock_scale.clamp(CLOCK_SCALE_MIN, CLOCK_SCALE_MAX),
                s.clock_24h,
                s.clock_date_format.clone(),
            )
        };
        // Toggle visibility natively: Slint/winit show/hide re-applies its own
        // popup styles, which would undo the child/layered styles set below.
        if !enabled {
            if self.visible.get() {
                let _ = crate::ui::hwnd_of(&window.window()).map(|h| unsafe {
                    let _ = ShowWindow(h, SW_HIDE);
                });
                self.visible.set(false);
            }
            return;
        }
        if !self.ensure_attached(window) {
            return;
        }
        let Some(host) = *self.host.borrow() else {
            return;
        };
        if !desktop::host_alive(host.hwnd) {
            *self.host.borrow_mut() = None;
            return;
        }
        let now = unsafe { GetLocalTime() };
        let fmt = if CLOCK_DATE_FORMATS.contains(&date_fmt.as_str()) {
            date_fmt.as_str()
        } else {
            CLOCK_DATE_FORMATS[0]
        };
        let (day, date, time) = format_clock(&now, hour24, fmt);

        let factor = scale_percent as f32 / 100.0;
        let dpi = window.window().scale_factor().max(0.25);
        let w = (WIDTH * factor * dpi).round() as i32;
        let h = (HEIGHT * factor * dpi).round() as i32;
        let (wx, wy, ww, wh) = crate::island::primary_work_area();
        let max_x = (ww as f32 / 2.0 - content_half_w(&day) * factor * dpi).max(0.0);
        let max_y = (wh as f32 / 2.0 - content_half_h() * factor * dpi).max(0.0);
        let cx = wx as f32 + ww as f32 / 2.0 + (clock_x as f32).clamp(-max_x, max_x);
        let cy = wy as f32 + wh as f32 / 2.0 + (clock_y as f32).clamp(-max_y, max_y);
        let mut origin = POINT { x: 0, y: 0 };
        let _ = unsafe { ClientToScreen(host.hwnd, &mut origin) };
        let x = cx.round() as i32 - w / 2 - origin.x;
        let y = cy.round() as i32 - h / 2 - origin.y;

        let mut applied = self.applied.borrow_mut();
        if applied.scale != factor {
            window.set_scale(factor);
            applied.scale = factor;
        }
        if applied.day != day {
            window.set_day(SharedString::from(&day));
            applied.day = day;
        }
        if applied.date != date {
            window.set_date_text(SharedString::from(&date));
            applied.date = date;
        }
        if applied.time != time {
            window.set_time_text(SharedString::from(&time));
            applied.time = time;
        }
        if !applied.positioned
            || !self.visible.get()
            || applied.x != x
            || applied.y != y
            || applied.w != w
            || applied.h != h
        {
            let flags = SWP_NOACTIVATE
                | SWP_SHOWWINDOW
                | if applied.positioned { SWP_NOZORDER } else { SWP_FRAMECHANGED };
            unsafe {
                let _ = SetWindowPos(self.native_hwnd(), host.behind, x, y, w, h, flags);
            }
            applied.x = x;
            applied.y = y;
            applied.w = w;
            applied.h = h;
            applied.positioned = true;
            self.visible.set(true);
        }
    }
}

pub struct Clock {
    ctx: Arc<ClockCtx>,
    _timer: Timer,
}

impl Drop for Clock {
    fn drop(&mut self) {
        if let Some(window) = self.ctx.window.borrow().as_ref() {
            let _ = window.hide();
        }
    }
}

impl Clock {
    pub fn new(core: Arc<AppCore>) -> anyhow::Result<Self> {
        let ctx = Arc::new(ClockCtx::new(core));
        if !ctx.ensure_window() {
            anyhow::bail!("failed to create clock window");
        }
        ctx.tick_once();
        let timer_ctx = ctx.clone();
        let timer = Timer::default();
        timer.start(
            TimerMode::Repeated,
            Duration::from_millis(TIMER_MS),
            move || timer_ctx.tick_once(),
        );
        Ok(Self {
            ctx,
            _timer: timer,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SYSTEMTIME {
        SYSTEMTIME {
            wYear: 2025,
            wMonth: 1,
            wDayOfWeek: 1,
            wDay: 27,
            wHour: 14,
            wMinute: 5,
            ..Default::default()
        }
    }

    #[test]
    fn formats_day_date_and_time() {
        let t = sample();
        let (day, date, time) = format_clock(&t, true, "%d %B, %Y.");
        assert_eq!(day, "MONDAY");
        assert_eq!(date, "27 JANUARY, 2025.");
        assert_eq!(time, "- 14:05 -");
        assert_eq!(format_date(&t, "%d %b %Y"), "27 JAN 2025");
        assert_eq!(format_time(&t, false), "- 02:05 PM -");
        let midnight = SYSTEMTIME { wHour: 0, wMinute: 9, ..t };
        assert_eq!(format_time(&midnight, false), "- 12:09 AM -");
        let noon = SYSTEMTIME { wHour: 12, wMinute: 0, ..t };
        assert_eq!(format_time(&noon, false), "- 12:00 PM -");
    }

    #[test]
    fn content_extent_stays_inside_canvas_and_covers_text() {
        // Every day name fits inside the canvas but allows the text close to the edge.
        for day in DAY_NAMES {
            let half_w = content_half_w(day);
            assert!(half_w > 200.0 && half_w < WIDTH / 2.0, "{day}: {half_w}");
        }
        // Wider names get a larger extent.
        assert!(content_half_w("WEDNESDAY") > content_half_w("SUNDAY"));
        assert!(content_half_w("FRIDAY") < content_half_w("SUNDAY"));
        let half_h = content_half_h();
        assert!(half_h > 100.0 && half_h < HEIGHT / 2.0);
        // The widest text must still fit in the default 1920px work area.
        assert!(WIDTH * 0.5 < content_half_w("WEDNESDAY") + 1920.0 / 2.0);
    }
}
