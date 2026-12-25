//! Background thread that injects `explorer_tap.dll` into Explorer and asks it
//! to clear the taskbar XAML background. Retries after Explorer restarts.

use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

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

static MODE: AtomicU32 = AtomicU32::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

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

pub fn start(mode: TaskbarMode) {
    let _ = std::fs::remove_file(std::env::temp_dir().join("dynamic_engine_tap.log"));
    MODE.store(mode_code(mode), Ordering::SeqCst);
    STOP.store(false, Ordering::SeqCst);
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

pub fn set_mode(mode: TaskbarMode) {
    MODE.store(mode_code(mode), Ordering::SeqCst);
}

fn mode_code(mode: TaskbarMode) -> u32 {
    // Interim mapping until the Task 3 `Appearance`/`pack_mode` rewrite.
    match mode {
        TaskbarMode::Off => 0,
        TaskbarMode::Clear | TaskbarMode::Opaque => 1,
        TaskbarMode::Blur | TaskbarMode::Acrylic => 2,
    }
}

pub fn shutdown() {
    STOP.store(true, Ordering::SeqCst);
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

unsafe fn find_tray() -> Option<HWND> {
    FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok()
}

unsafe fn send_appearance(
    tray: HWND,
    msg: u32,
    mode: u32,
    color: u32,
    pid: u32,
) -> (bool, usize) {
    if msg == 0 {
        return (false, 0);
    }
    let lparam = (((pid as u64) << 32) | color as u64) as isize;
    let mut result = 0usize;
    let ok = SendMessageTimeoutW(
        tray,
        msg,
        WPARAM(mode as usize),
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

    loop {
        let stopping = STOP.load(Ordering::SeqCst);
        let mode = MODE.load(Ordering::SeqCst);
        let enabled = mode != 0;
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
                    let _ = unsafe { send_appearance(tray, msg, 0, 0, 0) };
                }
                restore_pending = false;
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
            pause(Duration::from_millis(250));
            continue;
        }

        let Some(tray) = tray else {
            pause(Duration::from_millis(250));
            continue;
        };
        if tray_pid == 0 || tray_tid == 0 {
            pause(Duration::from_millis(250));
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
                        pause(Duration::from_millis(500));
                        continue;
                    }
                },
            };
            let proc = unsafe {
                GetProcAddress(module, PCSTR(b"CallWndProc\0".as_ptr()))
            };
            let Some(proc) = proc else {
                log("CallWndProc export missing");
                pause(Duration::from_millis(500));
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
                    pause(Duration::from_millis(500));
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

        let pid = std::process::id();
        let color = if mode == 2 { 0x99202020u32 } else { 0 };
        let (ok, result) = unsafe { send_appearance(tray, msg, mode, color, pid) };
        if ok && result == 1 {
            restore_pending = true;
            if hook.is_some() {
                if let Some(h) = hook.take() {
                    let _ = unsafe { UnhookWindowsHookEx(h) };
                }
                inject_started = None;
                log("taskbar appearance active, hook removed");
            }
        }
        pause(Duration::from_millis(if ok && result == 1 { 1000 } else { 250 }));
    }
}

fn load_tap() -> Option<HMODULE> {
    let path = std::env::current_exe()
        .ok()?
        .parent()?
        .join(DLL_NAME);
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
