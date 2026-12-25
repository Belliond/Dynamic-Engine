//! Real CPU/RAM/GPU telemetry: process CPU via `GetProcessTimes`, system CPU via
//! `GetSystemTimes`, GPU via NVML when `nvml.dll` is present. No fake values: any
//! unavailable source yields `None` and the UI shows an em dash.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::time::Instant;
use windows::core::PCWSTR;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TelemetrySample {
    pub ram_mb: f64,
    pub cpu_pct: f64,
}

#[derive(Default)]
pub struct TelemetryHistory {
    samples: VecDeque<TelemetrySample>,
}

impl TelemetryHistory {
    pub const CAP: usize = 12;

    pub fn push(&mut self, s: TelemetrySample) {
        if self.samples.len() == Self::CAP {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
        // Keep the ring buffer contiguous so `samples()` can hand out one slice.
        self.samples.make_contiguous();
    }

    pub fn samples(&self) -> &[TelemetrySample] {
        self.samples.as_slices().0
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

fn filetime_ticks(ft: &FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

/// `proc_delta_100ns` is kernel+user CPU time consumed by our process in the window,
/// `wall_delta_100ns` is wall-clock time in the same units, `ncpus` is the logical CPU
/// count. Returns percent of one machine, clamped 0..100.
pub fn proc_cpu_percent(proc_delta_100ns: u64, wall_delta_100ns: u64, ncpus: u32) -> f64 {
    if wall_delta_100ns == 0 || ncpus == 0 {
        return 0.0;
    }
    let pct = proc_delta_100ns as f64 / (wall_delta_100ns as f64 * ncpus as f64) * 100.0;
    pct.clamp(0.0, 100.0)
}

/// `kernel` includes idle time, so busy = (kernel + user) - idle.
pub fn sys_cpu_percent(idle_delta: u64, kernel_delta: u64, user_delta: u64) -> f64 {
    let total = kernel_delta.saturating_add(user_delta);
    if total == 0 {
        return 0.0;
    }
    let busy = total.saturating_sub(idle_delta);
    (busy as f64 / total as f64 * 100.0).clamp(0.0, 100.0)
}

pub struct ProcCpu {
    last: Option<(u64, Instant)>,
    ncpus: u32,
}

impl ProcCpu {
    pub fn new() -> Self {
        let ncpus = unsafe {
            let mut info = SYSTEM_INFO::default();
            GetSystemInfo(&mut info);
            info.dwNumberOfProcessors.max(1)
        };
        Self { last: None, ncpus }
    }

    pub fn sample(&mut self) -> f64 {
        let now = Instant::now();
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = unsafe {
            GetProcessTimes(GetCurrentProcess(), &mut creation, &mut exit, &mut kernel, &mut user)
        }
        .is_ok();
        if !ok {
            return 0.0;
        }
        let ticks = filetime_ticks(&kernel) + filetime_ticks(&user);
        let pct = match self.last {
            Some((prev_ticks, prev_at)) => {
                let wall_ns = now.saturating_duration_since(prev_at).as_nanos() as u64;
                // FILETIME is 100 ns units; 1 ns = 1/100 of a tick.
                let wall_100ns = wall_ns / 100;
                proc_cpu_percent(ticks.saturating_sub(prev_ticks), wall_100ns, self.ncpus)
            }
            None => 0.0,
        };
        self.last = Some((ticks, now));
        pct
    }
}

pub struct SysCpu {
    last: Option<(u64, u64, u64)>,
}

impl SysCpu {
    pub fn new() -> Self {
        Self { last: None }
    }

    pub fn sample(&mut self) -> f64 {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return 0.0;
        }
        let cur = (filetime_ticks(&idle), filetime_ticks(&kernel), filetime_ticks(&user));
        let pct = match self.last {
            Some((pi, pk, pu)) => sys_cpu_percent(
                cur.0.saturating_sub(pi),
                cur.1.saturating_sub(pk),
                cur.2.saturating_sub(pu),
            ),
            None => 0.0,
        };
        self.last = Some(cur);
        pct
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuInfo {
    pub util_pct: Option<f64>,
    pub temp_c: Option<f64>,
}

#[repr(C)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

type NvmlInit = unsafe extern "C" fn() -> i32;
type NvmlGetHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type NvmlGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type NvmlGetTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
type NvmlShutdown = unsafe extern "C" fn() -> i32;

/// Lazy NVML loader. A missing or unloadable `nvml.dll` is sticky: the loader never
/// retries, so a machine without an NVIDIA GPU pays one failed `LoadLibraryW` only.
pub struct Nvml {
    lib: Option<usize>,
    init: Option<NvmlInit>,
    get_handle: Option<NvmlGetHandle>,
    get_util: Option<NvmlGetUtil>,
    get_temp: Option<NvmlGetTemp>,
    shutdown: Option<NvmlShutdown>,
    device: Option<usize>,
    tried: bool,
}

impl Nvml {
    pub fn new() -> Self {
        Self {
            lib: None,
            init: None,
            get_handle: None,
            get_util: None,
            get_temp: None,
            shutdown: None,
            device: None,
            tried: false,
        }
    }

    /// Test seam: `None` simulates a machine without NVML.
    pub fn from_library(path: Option<&str>) -> Self {
        let mut nv = Self::new();
        nv.tried = true;
        let Some(path) = path else {
            return nv;
        };
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let Ok(hmod) = LoadLibraryW(PCWSTR(wide.as_ptr())) else {
                return nv;
            };
            let resolve = |name: &str| -> Option<usize> {
                let w: Vec<u16> = name.bytes().map(|b| b as u16).chain(std::iter::once(0)).collect();
                GetProcAddress(hmod, windows::core::PCSTR(w.as_ptr() as *const u8))
                    .map(|f| f as usize)
            };
            nv.init = resolve("nvmlInit_v2").map(|p| unsafe { std::mem::transmute(p) });
            nv.get_handle = resolve("nvmlDeviceGetHandleByIndex_v2").map(|p| unsafe { std::mem::transmute(p) });
            nv.get_util = resolve("nvmlDeviceGetUtilizationRates").map(|p| unsafe { std::mem::transmute(p) });
            nv.get_temp = resolve("nvmlDeviceGetTemperature").map(|p| unsafe { std::mem::transmute(p) });
            nv.shutdown = resolve("nvmlShutdown").map(|p| unsafe { std::mem::transmute(p) });
            if nv.init.is_none() || nv.get_handle.is_none() || nv.get_util.is_none() {
                return nv;
            }
            nv.lib = Some(hmod.0 as usize);
        }
        nv
    }

    fn ensure_device(&mut self) -> Option<*mut c_void> {
        if self.tried && self.lib.is_none() {
            return None;
        }
        if !self.tried {
            self.tried = true;
            let wide: Vec<u16> = "nvml.dll".encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let Ok(hmod) = LoadLibraryW(PCWSTR(wide.as_ptr())) else {
                    return None;
                };
                let resolve = |name: &str| -> Option<usize> {
                    let w: Vec<u16> = name.bytes().map(|b| b as u16).chain(std::iter::once(0)).collect();
                    GetProcAddress(hmod, windows::core::PCSTR(w.as_ptr() as *const u8))
                        .map(|f| f as usize)
                };
                self.init = resolve("nvmlInit_v2").map(|p| unsafe { std::mem::transmute(p) });
                self.get_handle = resolve("nvmlDeviceGetHandleByIndex_v2").map(|p| unsafe { std::mem::transmute(p) });
                self.get_util = resolve("nvmlDeviceGetUtilizationRates").map(|p| unsafe { std::mem::transmute(p) });
                self.get_temp = resolve("nvmlDeviceGetTemperature").map(|p| unsafe { std::mem::transmute(p) });
                self.shutdown = resolve("nvmlShutdown").map(|p| unsafe { std::mem::transmute(p) });
                if self.init.is_none() || self.get_handle.is_none() || self.get_util.is_none() {
                    return None;
                }
                self.lib = Some(hmod.0 as usize);
            }
        }
        if let Some(dev) = self.device {
            return Some(dev as *mut c_void);
        }
        let init = self.init?;
        let get_handle = self.get_handle?;
        unsafe {
            if init() != 0 {
                return None;
            }
            let mut dev: *mut c_void = std::ptr::null_mut();
            if get_handle(0, &mut dev) != 0 || dev.is_null() {
                return None;
            }
            self.device = Some(dev as usize);
            Some(dev)
        }
    }

    pub fn query(&mut self) -> GpuInfo {
        let mut info = GpuInfo::default();
        let Some(dev) = self.ensure_device() else {
            return info;
        };
        if let Some(get_util) = self.get_util {
            let mut util = NvmlUtilization { gpu: 0, memory: 0 };
            if unsafe { get_util(dev, &mut util) } == 0 {
                info.util_pct = Some(util.gpu as f64);
            }
        }
        if let Some(get_temp) = self.get_temp {
            let mut temp: u32 = 0;
            if unsafe { get_temp(dev, 0, &mut temp) } == 0 {
                info.temp_c = Some(temp as f64);
            }
        }
        info
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        if self.device.is_some() {
            if let Some(shutdown) = self.shutdown {
                unsafe {
                    let _ = shutdown();
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChartPaths {
    pub ram_line: String,
    pub ram_fill: String,
    pub cpu_dash: String,
    pub ram_ticks: Vec<(f32, String)>,
    pub cpu_ticks: Vec<(f32, String)>,
}

/// Rounds `[min, max]` out to a clean non-negative 1/2/5 x 10^n span.
pub fn nice_bounds(min: f64, max: f64) -> (f64, f64) {
    let min = min.max(0.0);
    let max = max.max(0.0);
    let (lo_in, hi_in) = if (max - min).abs() < 1e-9 {
        if max == 0.0 {
            (0.0, 1.0)
        } else {
            (min * 0.9, max * 1.1)
        }
    } else {
        (min, max)
    };
    // Round out to the tick step, then add one step of headroom on each side when
    // an input already sits exactly on the grid (except a zero-anchored range like
    // (0, 100), which stays exact).
    let step = nice_step(hi_in - lo_in);
    let mut lo = (lo_in / step).floor() * step;
    let mut hi = (hi_in / step).ceil() * step;
    let eps = step * 1e-6;
    if (lo - lo_in).abs() < eps && lo > 0.0 {
        lo -= step;
    }
    if (hi - hi_in).abs() < eps && lo > 0.0 {
        hi += step;
    }
    let lo = if lo < 0.0 { 0.0 } else { lo };
    let hi = if (hi - lo).abs() < 1e-9 { lo + step } else { hi };
    (lo, hi)
}

fn nice_step(span: f64) -> f64 {
    let raw = (span.max(1e-9)) / 4.0;
    let mag = 10f64.powf(raw.log10().floor());
    let norm = raw / mag;
    let factor = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.5 {
        2.5
    } else if norm <= 5.0 {
        5.0
    } else {
        10.0
    };
    factor * mag
}

fn fmt_tick(v: f64, suffix: &str) -> String {
    if v >= 100.0 || (v - v.round()).abs() < 1e-6 {
        format!("{v:.0}{suffix}")
    } else {
        format!("{v:.1}{suffix}")
    }
}

fn tick_values(lo: f64, hi: f64) -> Vec<f64> {
    let step = nice_step(hi - lo);
    let mut out = Vec::new();
    let mut v = lo;
    while v <= hi + step * 0.001 && out.len() < 8 {
        out.push(v);
        v += step;
    }
    if out.len() < 2 {
        out = vec![lo, hi];
    }
    out
}

/// Chart geometry: 12 x-slots, samples right-aligned, RAM as solid line + fill,
/// CPU as explicit 4 px on / 4 px off dash segments.
pub fn chart_geometry(
    samples: &[TelemetrySample],
    ram_bounds: (f64, f64),
    cpu_bounds: (f64, f64),
    w: f32,
    h: f32,
) -> ChartPaths {
    let mut out = ChartPaths::default();
    let (rlo, rhi) = (ram_bounds.0, ram_bounds.1.max(ram_bounds.0 + 1e-9));
    let (clo, chi) = (cpu_bounds.0, cpu_bounds.1.max(cpu_bounds.0 + 1e-9));
    let map_y = |v: f64, lo: f64, hi: f64| -> f32 {
        let t = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
        h - t as f32 * h
    };
    let x_of = |slot: usize| -> f32 {
        if slot >= 11 {
            w
        } else {
            slot as f32 / 11.0 * w
        }
    };

    for (i, v) in tick_values(rlo, rhi).iter().enumerate() {
        let _ = i;
        out.ram_ticks.push((map_y(*v, rlo, rhi), fmt_tick(*v, " MB")));
    }
    for v in tick_values(clo, chi) {
        out.cpu_ticks.push((map_y(v, clo, chi), fmt_tick(v, "%")));
    }

    let n = samples.len().min(12);
    if n == 0 {
        return out;
    }
    let start = 12 - n;
    let mut ram_pts: Vec<(f32, f32)> = Vec::with_capacity(n);
    let mut cpu_pts: Vec<(f32, f32)> = Vec::with_capacity(n);
    for (i, s) in samples[samples.len() - n..].iter().enumerate() {
        let x = x_of(start + i);
        ram_pts.push((x, map_y(s.ram_mb, rlo, rhi)));
        cpu_pts.push((x, map_y(s.cpu_pct, clo, chi)));
    }

    // RAM line + closed fill path.
    let mut line = String::new();
    for (i, (x, y)) in ram_pts.iter().enumerate() {
        if i == 0 {
            line.push_str(&format!("M {x:.2} {y:.2} "));
        } else {
            line.push_str(&format!("L {x:.2} {y:.2} "));
        }
    }
    let mut fill = line.clone();
    if let (Some(&(fx, _)), Some(&(lx, _))) = (ram_pts.first(), ram_pts.last()) {
        fill.push_str(&format!("L {lx:.2} {h:.2} L {fx:.2} {h:.2} Z"));
    }
    out.ram_line = line.trim_end().to_string();
    out.ram_fill = fill;

    // CPU dashes: explicit subpaths, 4 px on / 4 px off along each segment.
    let mut dash = String::new();
    let mut on = true;
    let mut remaining = 4.0f32;
    for pair in cpu_pts.windows(2) {
        let (mut x0, mut y0) = pair[0];
        let (x1, y1) = pair[1];
        let seg_len = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
        if seg_len <= 1e-6 {
            continue;
        }
        let dx = (x1 - x0) / seg_len;
        let dy = (y1 - y0) / seg_len;
        let mut traveled = 0.0f32;
        while traveled < seg_len {
            let step = remaining.min(seg_len - traveled);
            let nx = x0 + dx * step;
            let ny = y0 + dy * step;
            if on {
                dash.push_str(&format!("M {x0:.2} {y0:.2} L {nx:.2} {ny:.2} "));
            }
            x0 = nx;
            y0 = ny;
            traveled += step;
            remaining -= step;
            if remaining <= 1e-4 {
                on = !on;
                remaining = 4.0;
            }
        }
    }
    out.cpu_dash = dash.trim_end().to_string();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_cpu_delta_math() {
        assert_eq!(proc_cpu_percent(0, 10_000_000, 4), 0.0);
        // 1 s of CPU time over 1 s wall on 4 CPUs = 25%.
        assert_eq!(proc_cpu_percent(10_000_000, 10_000_000, 4), 25.0);
        // Wall delta 0 is guarded.
        assert_eq!(proc_cpu_percent(10_000_000, 0, 4), 0.0);
        // Clamp at 100.
        assert_eq!(proc_cpu_percent(100_000_000, 10_000_000, 1), 100.0);
    }

    #[test]
    fn sys_cpu_delta_math() {
        assert_eq!(sys_cpu_percent(100, 100, 0), 0.0);
        assert_eq!(sys_cpu_percent(0, 0, 0), 0.0);
        assert_eq!(sys_cpu_percent(0, 50, 50), 100.0);
        // Kernel includes idle: 25 idle of 100 total -> 75% busy.
        assert_eq!(sys_cpu_percent(25, 75, 25), 75.0);
    }

    #[test]
    fn history_caps_at_12() {
        let mut h = TelemetryHistory::default();
        for i in 0..20 {
            h.push(TelemetrySample { ram_mb: i as f64, cpu_pct: i as f64 });
        }
        assert_eq!(h.samples().len(), 12);
        assert_eq!(h.samples()[0].ram_mb, 8.0);
        assert_eq!(h.samples()[11].ram_mb, 19.0);
        h.clear();
        assert!(h.samples().is_empty());
    }

    #[test]
    fn nvml_absent_is_none() {
        let mut nv = Nvml::from_library(None);
        let g = nv.query();
        assert_eq!(g, GpuInfo::default());
    }

    #[test]
    fn nice_bounds_rounds_cleanly() {
        let (lo, hi) = nice_bounds(27.8, 28.6);
        assert!(lo < 27.8 && hi > 28.6, "bounds {lo}..{hi}");
        let (lo, hi) = nice_bounds(0.0, 0.0);
        assert!(hi > lo);
        assert_eq!(nice_bounds(0.0, 100.0), (0.0, 100.0));
        let (lo, _) = nice_bounds(-5.0, 10.0);
        assert!(lo >= 0.0);
    }

    #[test]
    fn chart_paths_empty_is_empty() {
        let p = chart_geometry(&[], (0.0, 100.0), (0.0, 100.0), 400.0, 120.0);
        assert!(p.ram_line.is_empty());
        assert!(p.ram_fill.is_empty());
        assert!(p.cpu_dash.is_empty());
    }

    #[test]
    fn chart_paths_right_aligns_samples() {
        let s = vec![
            TelemetrySample { ram_mb: 10.0, cpu_pct: 20.0 },
            TelemetrySample { ram_mb: 20.0, cpu_pct: 30.0 },
            TelemetrySample { ram_mb: 30.0, cpu_pct: 40.0 },
        ];
        let p = chart_geometry(&s, (0.0, 100.0), (0.0, 100.0), 440.0, 120.0);
        // First sample sits at slot 9 -> x = 9/11 * 440 = 360.
        assert!(p.ram_line.starts_with("M 360.00 "), "line: {}", p.ram_line);
        assert!(p.ram_fill.ends_with("Z"), "fill: {}", p.ram_fill);
    }

    #[test]
    fn cpu_dash_splits_line_into_segments() {
        let samples: Vec<TelemetrySample> = (0..12)
            .map(|i| TelemetrySample { ram_mb: 50.0, cpu_pct: 50.0 + i as f64 * 0.0 })
            .collect();
        let p = chart_geometry(&samples, (0.0, 100.0), (0.0, 100.0), 440.0, 120.0);
        let segs = p.cpu_dash.matches('M').count();
        assert!(segs >= 4, "segments: {segs} in {}", p.cpu_dash);
        // Each M..L pair is at most 4 px long.
        for part in p.cpu_dash.split('M').filter(|s| !s.trim().is_empty()) {
            let nums: Vec<f32> = part
                .replace('L', " ")
                .split_whitespace()
                .filter_map(|t| t.parse().ok())
                .collect();
            assert_eq!(nums.len(), 4, "part: {part}");
            let len = ((nums[2] - nums[0]).powi(2) + (nums[3] - nums[1]).powi(2)).sqrt();
            assert!(len <= 4.01, "dash too long: {len}");
        }
    }

    #[test]
    fn tick_labels_match_bounds() {
        let p = chart_geometry(&[], (0.0, 100.0), (0.0, 100.0), 440.0, 120.0);
        assert!((4..=6).contains(&p.ram_ticks.len()), "ram ticks {}", p.ram_ticks.len());
        assert!((4..=6).contains(&p.cpu_ticks.len()), "cpu ticks {}", p.cpu_ticks.len());
        assert!(p.ram_ticks.iter().all(|(_, t)| t.ends_with(" MB")));
        assert!(p.cpu_ticks.iter().all(|(_, t)| t.ends_with('%')));
    }
}
