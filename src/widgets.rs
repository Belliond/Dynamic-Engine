//! Desktop widgets: clock, counters, weather, visualizer. Four click-through Slint
//! windows parented into the same desktop shell layer as the wallpaper/clock, so
//! they sit behind desktop icons. Each window is created lazily on first enable.

use crate::app::AppCore;
use crate::config::config_dir;
use crate::wallpaper::desktop::{self, Host};
use crate::WidgetWindow;
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{GUID, Interface};
use windows::Win32::Foundation::{COLORREF, HWND, SYSTEMTIME};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::*;

// CLSID_MMDeviceEnumerator; not exported by the windows crate.
const CLSID_MMDEVICE_ENUMERATOR: GUID = GUID::from_u128(0xbcde0395_e52f_467c_8e3d_c4579291692e);

// Logical sizes; mirrored in ui/widgets.slint defaults. Physical size = logical * scale.
const SIZES: [(f32, f32); 4] = [
    (220.0, 86.0), // clock
    (150.0, 86.0), // counters
    (200.0, 74.0), // weather
    (92.0, 44.0),  // visualizer
];
const MARGIN: f32 = 20.0;
const TIMER_MS: u64 = 200;
const KEY_COLOR: u32 = 0x000000;

const DAY_NAMES: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `("HH:MM", "Thursday, 24 Dec 2026")`.
pub fn clock_lines(t: &SYSTEMTIME) -> (String, String) {
    let day = DAY_NAMES[(t.wDayOfWeek as usize) % 7];
    let month = MONTH_NAMES[((t.wMonth.clamp(1, 12)) - 1) as usize];
    (
        format!("{:02}:{:02}", t.wHour, t.wMinute),
        format!("{day}, {} {month} {}", t.wDay, t.wYear),
    )
}

/// Visualizer bar envelope: instant attack to `peak * gain`, exponential decay 0.82.
pub fn next_bars(prev: [f32; 5], peak: f32) -> [f32; 5] {
    const GAINS: [f32; 5] = [1.0, 0.72, 0.9, 0.62, 0.5];
    let mut out = [0.0f32; 5];
    let p = peak.clamp(0.0, 1.0);
    for i in 0..5 {
        let target = if p > 0.0 { p * GAINS[i] } else { 0.0 };
        out[i] = target.max(prev[i] * 0.82).clamp(0.0, 1.0);
    }
    out
}

/// Physical `(x, y, w, h)` rects for clock, counters, weather, visualizer.
pub fn widget_rects(work: (i32, i32, i32, i32), scale: f32) -> [(i32, i32, i32, i32); 4] {
    let (wx, wy, ww, wh) = work;
    let m = (MARGIN * scale).round() as i32;
    let size = |i: usize| -> (i32, i32) {
        (
            (SIZES[i].0 * scale).round() as i32,
            (SIZES[i].1 * scale).round() as i32,
        )
    };
    let (cw, ch) = size(0);
    let (nw, nh) = size(1);
    let (tw, th) = size(2);
    let (vw, vh) = size(3);
    [
        (wx + m, wy + m, cw, ch),
        (wx + ww - nw - m, wy + m, nw, nh),
        (wx + m, wy + wh - th - m, tw, th),
        (wx + ww - vw - m, wy + wh - vh - m, vw, vh),
    ]
}

#[derive(Default, PartialEq, Clone)]
struct Applied {
    line1: String,
    line2: String,
    cpu_pct: f32,
    ram_text: String,
    temp_text: String,
    weather_line: String,
    bars: [f32; 5],
    opacity: f32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale_bits: u32,
}

struct WidgetSlot {
    window: RefCell<Option<WidgetWindow>>,
    hwnd: Cell<isize>,
    host: RefCell<Option<Host>>,
    visible: Cell<bool>,
    positioned: Cell<bool>,
    applied: RefCell<Applied>,
}

impl Default for WidgetSlot {
    fn default() -> Self {
        Self {
            window: RefCell::new(None),
            hwnd: Cell::new(0),
            host: RefCell::new(None),
            visible: Cell::new(false),
            positioned: Cell::new(false),
            applied: RefCell::new(Applied::default()),
        }
    }
}

impl WidgetSlot {
    fn native_hwnd(&self) -> HWND {
        HWND(self.hwnd.get() as *mut c_void)
    }
}

struct Visualizer {
    meter: Option<IAudioMeterInformation>,
    last_sample: Option<Instant>,
    last_bars: [f32; 5],
}

struct WidgetsCtx {
    core: Arc<AppCore>,
    slots: [WidgetSlot; 4],
    last_sample: Cell<Option<Instant>>,
    weather_requested: Cell<bool>,
    viz: RefCell<Visualizer>,
}

fn new_window(kind: i32) -> anyhow::Result<WidgetWindow> {
    let parent = desktop::find_host().ok().map(|h| h.hwnd);
    desktop::with_slint_parent(parent, || {
        let window = WidgetWindow::new()?;
        window.set_kind(kind);
        let (w, h) = SIZES[kind as usize];
        window.set_win_width(w);
        window.set_win_height(h);
        // Create as a child of the desktop host right away; show then hide
        // before the event loop so winit creates the HWND without presenting it.
        window.show()?;
        window.hide()?;
        Ok(window)
    })
}

impl WidgetsCtx {
    fn ensure_window(&self, kind: usize) -> bool {
        let slot = &self.slots[kind];
        let dead = slot.hwnd.get() != 0
            && !unsafe { IsWindow(Some(HWND(slot.hwnd.get() as *mut c_void))).as_bool() };
        if !dead && slot.window.borrow().is_some() {
            return true;
        }
        if dead {
            eprintln!("Dynamic Engine: desktop host restarted, recreating widget {kind}");
        }
        *slot.window.borrow_mut() = None;
        slot.hwnd.set(0);
        *slot.host.borrow_mut() = None;
        slot.visible.set(false);
        slot.positioned.set(false);
        *slot.applied.borrow_mut() = Applied::default();
        match new_window(kind as i32) {
            Ok(w) => {
                *slot.window.borrow_mut() = Some(w);
                true
            }
            Err(e) => {
                eprintln!("Dynamic Engine: widget window {kind} create failed: {e}");
                false
            }
        }
    }

    fn ensure_attached(&self, kind: usize) -> bool {
        let slot = &self.slots[kind];
        let window = slot.window.borrow();
        let Some(window) = window.as_ref() else {
            return false;
        };
        let Some(hwnd) = crate::ui::hwnd_of(&window.window()) else {
            return false;
        };
        if slot.hwnd.get() == hwnd.0 as isize && slot.host.borrow().is_some() {
            // winit re-syncs its flags after the first show and strips our layered
            // styles; re-apply them and re-show/reposition.
            if desktop::keep_child_layered(hwnd) {
                slot.positioned.set(false);
            }
            return true;
        }
        let Ok(host) = desktop::find_host() else {
            return false;
        };
        if !window.window().is_visible() {
            let _ = window.show();
        }
        unsafe {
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
            let _ = SetParent(hwnd, Some(host.hwnd));
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(KEY_COLOR), 255, LWA_COLORKEY);
        }
        slot.hwnd.set(hwnd.0 as isize);
        *slot.host.borrow_mut() = Some(host);
        slot.positioned.set(false);
        true
    }

    fn hide_slot(&self, kind: usize) {
        let slot = &self.slots[kind];
        if slot.visible.get() && slot.hwnd.get() != 0 {
            unsafe {
                let _ = ShowWindow(slot.native_hwnd(), SW_HIDE);
            }
        }
        slot.visible.set(false);
    }

    /// Applies the new content/geometry to a slot; repositions only when needed.
    fn present(&self, kind: usize, rect: (i32, i32, i32, i32), scale: f32, content: Applied) {
        let slot = &self.slots[kind];
        let (x, y, w, h) = rect;
        let mut desired = content;
        desired.x = x;
        desired.y = y;
        desired.w = w;
        desired.h = h;
        desired.scale_bits = scale.to_bits();
        let old = slot.applied.borrow().clone();
        if old == desired && slot.visible.get() {
            return;
        }
        let window = slot.window.borrow();
        let Some(window) = window.as_ref() else {
            return;
        };
        if old.line1 != desired.line1 {
            window.set_line1(SharedString::from(desired.line1.clone()));
        }
        if old.line2 != desired.line2 {
            window.set_line2(SharedString::from(desired.line2.clone()));
        }
        if old.cpu_pct != desired.cpu_pct {
            window.set_cpu_pct(desired.cpu_pct);
        }
        if old.ram_text != desired.ram_text {
            window.set_ram_text(SharedString::from(desired.ram_text.clone()));
        }
        if old.temp_text != desired.temp_text {
            window.set_temp_text(SharedString::from(desired.temp_text.clone()));
        }
        if old.weather_line != desired.weather_line {
            window.set_weather_line(SharedString::from(desired.weather_line.clone()));
        }
        if old.bars != desired.bars {
            window.set_bars(ModelRc::new(VecModel::from(desired.bars.to_vec())));
        }
        if old.opacity != desired.opacity {
            window.set_card_opacity(desired.opacity);
        }
        let need_pos = !slot.positioned.get()
            || old.x != x
            || old.y != y
            || old.w != w
            || old.h != h
            || old.scale_bits != desired.scale_bits
            || !slot.visible.get();
        if need_pos {
            let host = match *slot.host.borrow() {
                Some(h) => h,
                None => return,
            };
            let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED;
            unsafe {
                let _ = SetWindowPos(slot.native_hwnd(), host.behind, x, y, w, h, flags);
            }
            slot.positioned.set(true);
            slot.visible.set(true);
        }
        drop(window);
        *slot.applied.borrow_mut() = desired;
    }

    fn tick(&self) {
        let (module, clock, counters, weather, viz, opacity) = {
            let s = self.core.settings.lock().unwrap();
            (
                s.module_widgets,
                s.widget_clock,
                s.widget_telemetry,
                s.widget_weather,
                s.widget_visualizer,
                s.widget_opacity as f32 / 100.0,
            )
        };
        if !module {
            for i in 0..4 {
                self.hide_slot(i);
            }
            self.weather_requested.set(false);
            self.release_visualizer();
            return;
        }
        let (wx, wy, ww, wh) = crate::island::primary_work_area();
        let scale = self
            .slots
            .iter()
            .find_map(|s| s.window.borrow().as_ref().map(|w| w.window().scale_factor()))
            .unwrap_or(1.0)
            .max(0.25);
        let rects = widget_rects((wx, wy, ww, wh), scale);
        let card_opacity = opacity;

        // Clock
        if clock {
            if self.ensure_window(0) && self.ensure_attached(0) {
                let now = unsafe { GetLocalTime() };
                let (l1, l2) = clock_lines(&now);
                let mut a = Applied::default();
                a.line1 = l1;
                a.line2 = l2;
                a.opacity = card_opacity;
                self.present(0, rects[0], scale, a);
            }
        } else {
            self.hide_slot(0);
        }

        // Counters
        if counters {
            if self.ensure_window(1) && self.ensure_attached(1) {
                let now = Instant::now();
                if self
                    .last_sample
                    .get()
                    .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(1000))
                {
                    self.last_sample.set(Some(now));
                    self.core.sample_widget_counters(now);
                }
                let (cpu, ram) = {
                    let tel = self.core.telemetry.lock().unwrap();
                    (tel.widget_cpu_pct, tel.widget_ram_mb)
                };
                let mut a = Applied::default();
                a.line1 = format!("{cpu:.0}%");
                a.ram_text = format!("{ram:.0} MB");
                a.cpu_pct = cpu as f32;
                a.opacity = card_opacity;
                self.present(1, rects[1], scale, a);
            }
        } else {
            self.hide_slot(1);
        }

        // Weather
        if weather {
            if self.ensure_window(2) && self.ensure_attached(2) {
                let state = self.core.weather.lock().unwrap().clone();
                let (temp, line) = match &state {
                    crate::weather::WeatherState::Ready { temp_c, city, desc, .. } => (
                        format!("{temp_c:.0}°C"),
                        format!("{city} · {desc}"),
                    ),
                    crate::weather::WeatherState::Loading => ("—".to_string(), "Weather".to_string()),
                    crate::weather::WeatherState::Unavailable => {
                        ("—".to_string(), "Weather unavailable".to_string())
                    }
                    crate::weather::WeatherState::Disabled => {
                        if !self.weather_requested.get() {
                            self.weather_requested.set(true);
                            *self.core.weather.lock().unwrap() = crate::weather::WeatherState::Loading;
                            crate::weather::spawn_refresh(
                                self.core.clone(),
                                config_dir().join("weather.json"),
                            );
                        }
                        ("—".to_string(), "Weather".to_string())
                    }
                };
                let mut a = Applied::default();
                a.temp_text = temp;
                a.weather_line = line;
                a.opacity = card_opacity;
                self.present(2, rects[2], scale, a);
            }
        } else {
            self.hide_slot(2);
            self.weather_requested.set(false);
            *self.core.weather.lock().unwrap() = crate::weather::WeatherState::Disabled;
        }

        // Visualizer
        if viz {
            if self.ensure_window(3) && self.ensure_attached(3) {
                let mut v = self.viz.borrow_mut();
                let now = Instant::now();
                let due = v
                    .last_sample
                    .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(100));
                if due {
                    v.last_sample = Some(now);
                    if v.meter.is_none() {
                        v.meter = open_meter();
                    }
                    let peak = v
                        .meter
                        .as_ref()
                        .and_then(|m| unsafe { m.GetPeakValue().ok() })
                        .unwrap_or(0.0);
                    v.last_bars = next_bars(v.last_bars, peak);
                }
                let bars = v.last_bars;
                drop(v);
                let mut a = Applied::default();
                a.bars = bars;
                a.opacity = card_opacity;
                self.present(3, rects[3], scale, a);
            }
        } else {
            self.release_visualizer();
            self.hide_slot(3);
        }
    }

    fn release_visualizer(&self) {
        let mut v = self.viz.borrow_mut();
        if v.meter.is_some() || v.last_bars != [0.0; 5] {
            v.meter = None;
            v.last_sample = None;
            v.last_bars = [0.0; 5];
            if self.slots[3].visible.get() {
                if let Some(w) = self.slots[3].window.borrow().as_ref() {
                    w.set_bars(ModelRc::new(VecModel::from(vec![0.0f32; 5])));
                }
            }
        }
    }
}

fn open_meter() -> Option<IAudioMeterInformation> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&CLSID_MMDEVICE_ENUMERATOR, None, CLSCTX_ALL).ok()?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None).ok()
    }
}

pub struct Widgets {
    ctx: Arc<WidgetsCtx>,
    _timer: Timer,
}

impl Drop for Widgets {
    fn drop(&mut self) {
        for slot in &self.ctx.slots {
            if let Some(w) = slot.window.borrow().as_ref() {
                let _ = w.hide();
            }
        }
    }
}

impl Widgets {
    pub fn new(core: Arc<AppCore>) -> anyhow::Result<Self> {
        let ctx = Arc::new(WidgetsCtx {
            core,
            slots: Default::default(),
            last_sample: Cell::new(None),
            weather_requested: Cell::new(false),
            viz: RefCell::new(Visualizer {
                meter: None,
                last_sample: None,
                last_bars: [0.0; 5],
            }),
        });
        let timer_ctx = ctx.clone();
        let timer = Timer::default();
        timer.start(
            TimerMode::Repeated,
            Duration::from_millis(TIMER_MS),
            move || timer_ctx.tick(),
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

    #[test]
    fn bar_smoothing_tracks_peak_and_decays() {
        let b = next_bars([0.0; 5], 1.0);
        assert_eq!(b, [1.0, 0.72, 0.9, 0.62, 0.5]);
        let d = next_bars(b, 0.0);
        for i in 0..5 {
            assert!((d[i] - b[i] * 0.82).abs() < 1e-6, "bar {i}: {}", d[i]);
        }
        assert_eq!(next_bars([0.0; 5], 1.0), [1.0, 0.72, 0.9, 0.62, 0.5]);
        // Instant attack is clamped to the peak*gain envelope; decay never exceeds it.
        let held = next_bars([1.0; 5], 1.0);
        assert_eq!(held, [1.0, 0.82, 0.9, 0.82, 0.82]);
        assert_eq!(next_bars([0.0; 5], 0.0), [0.0; 5]);
        assert!(next_bars([0.9; 5], 2.0).iter().all(|&v| v <= 1.0));
    }

    #[test]
    fn widget_rects_use_20px_margins() {
        assert_eq!(
            widget_rects((0, 0, 1920, 1040), 1.0),
            [
                (20, 20, 220, 86),
                (1750, 20, 150, 86),
                (20, 946, 200, 74),
                (1808, 976, 92, 44),
            ]
        );
        assert_eq!(
            widget_rects((0, 0, 1920, 1040), 1.25),
            [
                (25, 25, 275, 108),
                (1707, 25, 188, 108),
                (25, 922, 250, 93),
                (1780, 960, 115, 55),
            ]
        );
    }

    #[test]
    fn clock_lines_format_english() {
        let t = SYSTEMTIME {
            wYear: 2026,
            wMonth: 12,
            wDayOfWeek: 4,
            wDay: 24,
            wHour: 22,
            wMinute: 4,
            ..Default::default()
        };
        assert_eq!(clock_lines(&t), ("22:04".to_string(), "Thursday, 24 Dec 2026".to_string()));
        let midnight = SYSTEMTIME { wHour: 0, wMinute: 0, ..t };
        assert_eq!(clock_lines(&midnight).0, "00:00");
    }
}
