//! Background thread that injects `explorer_tap.dll` into Explorer and asks it
//! to restyle the taskbar XAML background. Retries after Explorer restarts.

use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::app::AppCore;
use crate::config::TaskbarMode;
use windows::core::{w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HMODULE, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowThreadProcessId, RegisterWindowMessageW, SendMessageTimeoutW,
    SendNotifyMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, HOOKPROC, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, WH_CALLWNDPROC, WM_NULL,
};

const DLL_NAME: &str = "explorer_tap.dll";
const INJECT_TIMEOUT: Duration = Duration::from_secs(15);
// Injected too early in Explorer startup, XAML diagnostics initialization fails.
const EXPLORER_SETTLE: Duration = Duration::from_secs(4);

/// Taskbar appearance sent to the injected tap through `SendMessageTimeoutW`.
///
/// `wparam` layout: `mode_code` bits 0..3, `opacity` bits 4..10, `floating` bit 11,
/// `border` bit 12. `lparam` keeps the tap decode order: low 32 bits RGB
/// (`r | (g << 8) | (b << 16)`), high 32 bits caller pid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appearance {
    pub mode: TaskbarMode, // Off = restore Explorer
    pub opacity: i32,      // 0..=95
    pub tint: [u8; 3],
    pub floating: bool,
    pub border: bool,
}

impl Appearance {
    pub fn from_settings(s: &crate::config::Settings) -> Self {
        Self {
            mode: s.effective_taskbar(),
            opacity: s.taskbar_opacity,
            tint: s.taskbar_tint,
            floating: s.taskbar_floating,
            border: s.taskbar_border,
        }
    }

    /// Packs mode, opacity and flags into the `wparam` layout.
    pub fn pack(&self) -> u32 {
        let mode = pack_mode(self.mode) & 0xF;
        let opacity = (self.opacity.clamp(0, 95) as u32) << 4;
        let floating = (self.floating as u32) << 11;
        let border = (self.border as u32) << 12;
        mode | opacity | floating | border
    }

    /// Returns `(mode_code, opacity, floating, border)` from a packed `wparam`.
    pub fn unpack(w: u32) -> (u32, i32, bool, bool) {
        let mode = w & 0xF;
        let opacity = ((w >> 4) & 0x7F) as i32;
        let floating = (w >> 11) & 1 != 0;
        let border = (w >> 12) & 1 != 0;
        (mode, opacity, floating, border)
    }
}

/// Packs a mode into its 4-bit wire code: Off=0, Clear=1, Blur=2, Acrylic=3, Opaque=4.
pub fn pack_mode(mode: TaskbarMode) -> u32 {
    match mode {
        TaskbarMode::Off => 0,
        TaskbarMode::Clear => 1,
        TaskbarMode::Blur => 2,
        TaskbarMode::Acrylic => 3,
        TaskbarMode::Opaque => 4,
    }
}

/// Solid fill alpha for Clear/Opaque, or the tint opacity for Blur/Acrylic, in 0..=255.
pub fn effective_alpha(mode: TaskbarMode, opacity: i32) -> u8 {
    let pct = match mode {
        TaskbarMode::Off => return 0,
        TaskbarMode::Clear => opacity.clamp(0, 15),
        TaskbarMode::Opaque => return 240,
        TaskbarMode::Blur | TaskbarMode::Acrylic => opacity.clamp(0, 100),
    };
    ((pct as f64 / 100.0) * 255.0).round() as u8
}

/// Packs a tint into the `lparam` low word: `rgb = r | (g << 8) | (b << 16)`.
fn pack_rgb(tint: [u8; 3]) -> u32 {
    tint[0] as u32 | (tint[1] as u32) << 8 | (tint[2] as u32) << 16
}

static PACKED: AtomicU32 = AtomicU32::new(0);
/// Packed `lparam` low word (`r | g << 8 | b << 16`); `wparam` does not carry the tint.
static RGB: AtomicU32 = AtomicU32::new(0);
static WAKE_LOCK: Mutex<()> = Mutex::new(());
static WAKE: Condvar = Condvar::new();
static STOP: AtomicBool = AtomicBool::new(false);
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
/// Optional activity sink, set by `set_activity_core` once `AppCore` exists.
static ACTIVITY_CORE: OnceLock<Weak<AppCore>> = OnceLock::new();

/// Registers the `AppCore` used to record "Taskbar applied" / "Explorer restarted"
/// activity for the island Notice mode. Safe to call once at startup.
pub fn set_activity_core(core: std::sync::Arc<AppCore>) {
    let _ = ACTIVITY_CORE.set(std::sync::Arc::downgrade(&core));
}

fn record_activity(title: &str, detail: &str) {
    if let Some(core) = ACTIVITY_CORE.get().and_then(Weak::upgrade) {
        core.record_activity(title, detail);
    }
}

fn mode_label(mode_code: u32) -> &'static str {
    match mode_code {
        1 => "Clear",
        2 => "Blur",
        3 => "Acrylic",
        4 => "Opaque",
        _ => "Off",
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn log(msg: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("dynamic_engine_tap.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[host {}] {msg}", std::process::id());
    }
}

pub fn start(appearance: Appearance) {
    let _ = std::fs::remove_file(std::env::temp_dir().join("dynamic_engine_tap.log"));
    {
        let _guard = lock(&WAKE_LOCK);
        PACKED.store(appearance.pack(), Ordering::SeqCst);
        RGB.store(pack_rgb(appearance.tint), Ordering::SeqCst);
        STOP.store(false, Ordering::SeqCst);
        WAKE.notify_all();
    }
    let mut slot = lock(&THREAD);
    if slot.is_some() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("taskbar".into())
        .spawn(run);
    match spawned {
        Ok(handle) => *slot = Some(handle),
        Err(e) => eprintln!("Dynamic Engine: taskbar thread failed: {e}"),
    }
}

/// Stores a new appearance and wakes the worker so it applies immediately.
pub fn apply(appearance: Appearance) {
    let _guard = lock(&WAKE_LOCK);
    PACKED.store(appearance.pack(), Ordering::SeqCst);
    RGB.store(pack_rgb(appearance.tint), Ordering::SeqCst);
    WAKE.notify_all();
}

pub fn shutdown() {
    {
        let _guard = lock(&WAKE_LOCK);
        STOP.store(true, Ordering::SeqCst);
        WAKE.notify_all();
    }
    let handle = lock(&THREAD).take();
    if let Some(handle) = handle {
        let _ = handle.join();
    }
}

/// Sleep in small steps so quitting is not blocked by the Explorer settle wait.
fn pause(duration: Duration) {
    let deadline = Instant::now() + duration;
    while !STOP.load(Ordering::SeqCst) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// Waits up to `duration` for `apply`/`shutdown`, returning early as soon as the
/// stored appearance changes so updates are applied without waiting out the poll.
fn wait_for_change(seen_packed: u32, seen_rgb: u32, duration: Duration) {
    let deadline = Instant::now() + duration;
    let mut guard = lock(&WAKE_LOCK);
    loop {
        if STOP.load(Ordering::SeqCst)
            || PACKED.load(Ordering::SeqCst) != seen_packed
            || RGB.load(Ordering::SeqCst) != seen_rgb
        {
            return;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        let (g, _) = WAKE
            .wait_timeout(guard, left)
            .unwrap_or_else(|e| e.into_inner());
        guard = g;
    }
}

unsafe fn find_tray() -> Option<HWND> {
    FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok()
}

unsafe fn send_appearance(
    tray: HWND,
    msg: u32,
    packed: u32,
    rgb: u32,
    pid: u32,
) -> (bool, usize) {
    if msg == 0 {
        return (false, 0);
    }
    let lparam = (((pid as u64) << 32) | rgb as u64) as isize;
    let mut result = 0usize;
    let ok = SendMessageTimeoutW(
        tray,
        msg,
        WPARAM(packed as usize),
        LPARAM(lparam),
        SMTO_ABORTIFHUNG | SMTO_BLOCK,
        1000,
        Some(&mut result),
    );
    (ok.0 != 0, result)
}

fn run() {
    let msg = unsafe { RegisterWindowMessageW(w!("DynamicEngineTaskbarAppearance")) };
    let mut hmod: Option<HMODULE> = None;
    let mut active_pid: Option<u32> = None;
    let mut hook: Option<HHOOK> = None;
    let mut inject_started: Option<Instant> = None;
    let mut restore_pending = false;
    let mut seen_pid = 0u32;
    let mut seen_at = Instant::now();
    // Last appearance the tap accepted: (packed wparam, rgb, tray pid).
    let mut applied: Option<(u32, u32, u32)> = None;

    loop {
        let stopping = STOP.load(Ordering::SeqCst);
        let (packed, rgb) = {
            let _guard = lock(&WAKE_LOCK);
            (PACKED.load(Ordering::SeqCst), RGB.load(Ordering::SeqCst))
        };
        let (mode_code, _, _, _) = Appearance::unpack(packed);
        let enabled = mode_code != 0;
        let tray = unsafe { find_tray() };
        let tray_pid = tray
            .map(|h| {
                let mut pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(h, Some(&mut pid));
                }
                pid
            })
            .unwrap_or(0);
        let tray_tid = tray
            .map(|h| unsafe { GetWindowThreadProcessId(h, None) })
            .unwrap_or(0);
        if tray_pid != seen_pid {
            seen_pid = tray_pid;
            seen_at = Instant::now();
        }

        if let Some(old_pid) = active_pid {
            if tray_pid != 0 && old_pid != tray_pid {
                if let Some(h) = hook.take() {
                    let _ = unsafe { UnhookWindowsHookEx(h) };
                }
                active_pid = None;
                inject_started = None;
                restore_pending = false;
                applied = None;
                record_activity("Explorer restarted", "Taskbar reapplied");
            }
        }

        if stopping {
            if let Some(tray) = tray {
                let _ = unsafe { send_appearance(tray, msg, 0, 0, 0) };
            }
            if let Some(h) = hook.take() {
                let _ = unsafe { UnhookWindowsHookEx(h) };
            }
            break;
        }

        if !enabled {
            if restore_pending {
                if let Some(tray) = tray {
                    // Mode 0 is the restore signal; the tap ignores the flags.
                    let _ = unsafe { send_appearance(tray, msg, 0, 0, 0) };
                }
                restore_pending = false;
                applied = None;
            }
            if hook.is_some() {
                if inject_started.is_some_and(|t| t.elapsed() > INJECT_TIMEOUT) {
                    if let Some(h) = hook.take() {
                        let _ = unsafe { UnhookWindowsHookEx(h) };
                    }
                    active_pid = None;
                    inject_started = None;
                } else if let Some(tray) = tray {
                    let (ok, result) = unsafe { send_appearance(tray, msg, 0, 0, 0) };
                    if ok && result == 1 {
                        if let Some(h) = hook.take() {
                            let _ = unsafe { UnhookWindowsHookEx(h) };
                        }
                        inject_started = None;
                        log("tap finished while disabled");
                    }
                }
            }
            wait_for_change(packed, rgb, Duration::from_millis(250));
            continue;
        }

        let Some(tray) = tray else {
            wait_for_change(packed, rgb, Duration::from_millis(250));
            continue;
        };
        if tray_pid == 0 || tray_tid == 0 {
            wait_for_change(packed, rgb, Duration::from_millis(250));
            continue;
        }

        if active_pid != Some(tray_pid) {
            if let Some(h) = hook.take() {
                let _ = unsafe { UnhookWindowsHookEx(h) };
            }
            inject_started = None;
            let remaining = EXPLORER_SETTLE.saturating_sub(seen_at.elapsed());
            if !remaining.is_zero() {
                pause(remaining);
                if STOP.load(Ordering::SeqCst) {
                    continue;
                }
            }
            let module = match hmod {
                Some(h) => h,
                None => match load_tap() {
                    Some(h) => {
                        hmod = Some(h);
                        h
                    }
                    None => {
                        wait_for_change(packed, rgb, Duration::from_millis(500));
                        continue;
                    }
                },
            };
            let proc = unsafe {
                GetProcAddress(module, PCSTR(b"CallWndProc\0".as_ptr()))
            };
            let Some(proc) = proc else {
                log("CallWndProc export missing");
                wait_for_change(packed, rgb, Duration::from_millis(500));
                continue;
            };
            let hookproc: HOOKPROC = unsafe { std::mem::transmute(proc) };
            match unsafe {
                SetWindowsHookExW(WH_CALLWNDPROC, hookproc, Some(HINSTANCE(module.0)), tray_tid)
            } {
                Ok(hh) => {
                    hook = Some(hh);
                    active_pid = Some(tray_pid);
                    inject_started = Some(Instant::now());
                    let _ = unsafe { SendNotifyMessageW(tray, WM_NULL, WPARAM(0), LPARAM(0)) };
                    log(&format!(
                        "hook installed explorer pid={tray_pid} tid={tray_tid}"
                    ));
                }
                Err(e) => {
                    log(&format!("SetWindowsHookExW failed: {e}"));
                    active_pid = None;
                    wait_for_change(packed, rgb, Duration::from_millis(500));
                    continue;
                }
            }
        }

        if hook.is_some() {
            if inject_started.is_some_and(|t| t.elapsed() > INJECT_TIMEOUT) {
                log("tap initialization timed out");
                if let Some(h) = hook.take() {
                    let _ = unsafe { UnhookWindowsHookEx(h) };
                }
                active_pid = None;
                inject_started = None;
                continue;
            }
        }

        // Only resend when the appearance (wparam or tint rgb) or the target
        // Explorer process changed. Re-read after the settle wait above so an
        // `apply()` that arrived meanwhile is sent now, not one iteration late.
        let (packed, rgb) = {
            let _guard = lock(&WAKE_LOCK);
            (PACKED.load(Ordering::SeqCst), RGB.load(Ordering::SeqCst))
        };
        if Appearance::unpack(packed).0 == 0 {
            // Module turned off while waiting; let the restore path handle it.
            continue;
        }
        let current = (packed, rgb, tray_pid);
        if applied != Some(current) {
            let pid = std::process::id();
            let (ok, result) = unsafe { send_appearance(tray, msg, packed, rgb, pid) };
            if ok && result == 1 {
                applied = Some(current);
                restore_pending = true;
                record_activity("Taskbar", &format!("{} applied", mode_label(Appearance::unpack(packed).0)));
                if hook.is_some() {
                    if let Some(h) = hook.take() {
                        let _ = unsafe { UnhookWindowsHookEx(h) };
                    }
                    inject_started = None;
                    log("taskbar appearance active, hook removed");
                }
            }
        }
        let idle = if applied == Some(current) { 1000 } else { 250 };
        wait_for_change(packed, rgb, Duration::from_millis(idle));
    }
}

/// FNV-1a of the tap binary so each build gets a distinct module file name.
fn tap_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Explorer keeps an injected tap module mapped until it exits, and Windows
/// reuses the loaded module for the same DLL name. Loading a content-hashed
/// copy from %TEMP% lets an updated build take effect without restarting
/// Explorer.
fn load_tap() -> Option<HMODULE> {
    let src = std::env::current_exe()
        .ok()?
        .parent()?
        .join(DLL_NAME);
    let bytes = std::fs::read(&src).ok()?;
    let name = format!("dynamic_engine_tap_{:016x}.dll", tap_hash(&bytes));
    let path = std::env::temp_dir().join(&name);
    let present = std::fs::metadata(&path).is_ok_and(|m| m.len() as usize == bytes.len());
    if !present {
        let tmp = path.with_extension("tmp");
        if let Err(e) = std::fs::write(&tmp, &bytes).and_then(|_| std::fs::rename(&tmp, &path)) {
            log(&format!("copying tap to {} failed: {e}", path.display()));
            return None;
        }
    }
    // Best-effort cleanup of older build copies still unlocked.
    if let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) {
        for entry in entries.flatten() {
            let file = entry.file_name();
            let Some(file) = file.to_str() else { continue };
            if file.starts_with("dynamic_engine_tap_")
                && file.ends_with(".dll")
                && file != name
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    match unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
        Ok(h) => Some(h),
        Err(e) => {
            log(&format!("LoadLibraryW({}) failed: {e}", path.display()));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Settings, TaskbarMode};

    #[test]
    fn clear_alpha_caps_at_15_percent() {
        assert_eq!(effective_alpha(TaskbarMode::Clear, 10), 26);
        assert_eq!(effective_alpha(TaskbarMode::Clear, 15), 38);
        assert_eq!(effective_alpha(TaskbarMode::Clear, 95), 38);
        assert_eq!(effective_alpha(TaskbarMode::Clear, 0), 0);
    }

    #[test]
    fn opaque_alpha_is_94_percent() {
        assert_eq!(effective_alpha(TaskbarMode::Opaque, 10), 240);
        assert_eq!(effective_alpha(TaskbarMode::Opaque, 50), 240);
        assert_eq!(effective_alpha(TaskbarMode::Opaque, 95), 240);
    }

    #[test]
    fn blur_acrylic_alpha_follows_opacity() {
        assert_eq!(effective_alpha(TaskbarMode::Blur, 28), 71);
        assert_eq!(effective_alpha(TaskbarMode::Acrylic, 50), 128);
        assert_eq!(effective_alpha(TaskbarMode::Blur, 0), 0);
        assert_eq!(effective_alpha(TaskbarMode::Off, 50), 0);
    }

    #[test]
    fn packing_roundtrip() {
        assert_eq!(pack_mode(TaskbarMode::Off), 0);
        assert_eq!(pack_mode(TaskbarMode::Clear), 1);
        assert_eq!(pack_mode(TaskbarMode::Blur), 2);
        assert_eq!(pack_mode(TaskbarMode::Acrylic), 3);
        assert_eq!(pack_mode(TaskbarMode::Opaque), 4);

        let a = Appearance {
            mode: TaskbarMode::Clear,
            opacity: 10,
            tint: [6, 11, 21],
            floating: true,
            border: true,
        };
        let w = a.pack();
        assert_eq!(w, 1 | (10 << 4) | (1 << 11) | (1 << 12));
        assert_eq!(Appearance::unpack(w), (1, 10, true, true));

        for mode in [
            TaskbarMode::Clear,
            TaskbarMode::Blur,
            TaskbarMode::Acrylic,
            TaskbarMode::Opaque,
        ] {
            let a = Appearance {
                mode,
                opacity: 95,
                tint: [210, 225, 245],
                floating: false,
                border: true,
            };
            let (m, opacity, floating, border) = Appearance::unpack(a.pack());
            assert_eq!(m, pack_mode(mode));
            assert_eq!(opacity, 95);
            assert!(!floating);
            assert!(border);
        }

        // `from_settings` maps the effective mode and the appearance fields.
        let mut s = Settings::default();
        s.taskbar = TaskbarMode::Blur;
        s.taskbar_opacity = 28;
        s.taskbar_tint = [13, 24, 46];
        s.taskbar_floating = true;
        s.taskbar_border = true;
        assert_eq!(
            Appearance::from_settings(&s),
            Appearance {
                mode: TaskbarMode::Blur,
                opacity: 28,
                tint: [13, 24, 46],
                floating: true,
                border: true,
            }
        );
        s.module_taskbar = false;
        assert_eq!(Appearance::from_settings(&s).mode, TaskbarMode::Off);
    }

    #[test]
    fn off_packs_zero_mode() {
        let off = Appearance {
            mode: TaskbarMode::Off,
            opacity: 10,
            tint: [6, 11, 21],
            floating: true,
            border: true,
        };
        let w = off.pack();
        assert_eq!(w & 0xF, 0);
        assert_eq!(Appearance::unpack(w), (0, 10, true, true));
        let plain = Appearance {
            floating: false,
            border: false,
            ..off
        };
        assert_eq!(plain.pack(), 10 << 4);
        assert_eq!(Appearance::unpack(plain.pack()), (0, 10, false, false));
    }

    #[test]
    fn rgb_packing_matches_tap_decode() {
        let rgb = pack_rgb([6, 11, 21]);
        assert_eq!(rgb, 0x00150B06);
        let r = rgb & 0xFF;
        let g = (rgb >> 8) & 0xFF;
        let b = (rgb >> 16) & 0xFF;
        assert_eq!((r, g, b), (6, 11, 21));
    }
}
