//! System tray icon + popup menu on its own Win32 message-loop thread.

use crate::app::{AppCore, AppEvent};
use crate::config::TaskbarMode;
use std::ffi::c_void;
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_SHOW_LIBRARY: u32 = WM_APP + 2;
const TRAY_UID: u32 = 1;
const TRAY_CLASS: PCWSTR = w!("DynamicEngineTray");
const TRAY_TITLE: PCWSTR = w!("Dynamic Engine Tray");

const ID_SHOW: u32 = 1;
const ID_PAUSE: u32 = 2;
const ID_ISLAND: u32 = 3;
const ID_QUIT: u32 = 4;
const ID_OVERLAY: u32 = 5;
const ID_TASKBAR_CLEAR: u32 = 6;
const ID_TASKBAR_ACRYLIC: u32 = 7;
const ID_CLOCK: u32 = 8;

struct TrayCtx {
    core: Arc<AppCore>,
    app_tx: Sender<AppEvent>,
}

pub struct TrayHandle {
    hwnd: isize,
}

impl TrayHandle {
    pub fn stop(&self) {
        if self.hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.hwnd as *mut c_void)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn append_item(menu: HMENU, flags: MENU_ITEM_FLAGS, id: u32, text: &str) {
    let w = wide(text);
    let _ = AppendMenuW(menu, flags, id as usize, PCWSTR(w.as_ptr()));
}

unsafe fn show_menu(hwnd: HWND, ctx: &TrayCtx) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let (paused, island, taskbar, clock) = {
        let s = ctx.core.settings.lock().unwrap();
        (s.paused, s.island_enabled, s.effective_taskbar(), s.clock_enabled)
    };
    append_item(menu, MF_STRING, ID_SHOW, "Open Dynamic Engine");
    append_item(
        menu,
        MF_STRING,
        ID_PAUSE,
        if paused { "Resume wallpaper" } else { "Pause wallpaper" },
    );
    append_item(
        menu,
        MF_STRING,
        ID_ISLAND,
        if island { "Hide Dynamic Island" } else { "Show Dynamic Island" },
    );
    let check = |on: bool| if on { MF_CHECKED } else { MF_STRING };
    append_item(menu, MF_STRING | check(clock), ID_CLOCK, "Desktop clock");
    append_item(
        menu,
        MF_STRING | check(taskbar == TaskbarMode::Clear),
        ID_TASKBAR_CLEAR,
        "Transparent taskbar",
    );
    append_item(
        menu,
        MF_STRING | check(taskbar == TaskbarMode::Acrylic),
        ID_TASKBAR_ACRYLIC,
        "Acrylic taskbar (blur)",
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    append_item(
        menu,
        MF_STRING,
        ID_OVERLAY,
        "Hide my FPS from the NVIDIA overlay",
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    append_item(menu, MF_STRING, ID_QUIT, "Quit Dynamic Engine");

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
        pt.x,
        pt.y,
        None,
        hwnd,
        None,
    )
    .0 as u32;
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);

    match cmd {
        ID_SHOW => {
            let _ = ctx.app_tx.send(AppEvent::ShowLibrary);
        }
        ID_PAUSE => ctx.core.set_paused(!paused),
        ID_ISLAND => ctx.core.set_island_enabled(!island),
        ID_CLOCK => ctx.core.set_clock_enabled(!clock),
        ID_TASKBAR_CLEAR => ctx.core.set_taskbar_mode(if taskbar == TaskbarMode::Clear {
            TaskbarMode::Off
        } else {
            TaskbarMode::Clear
        }),
        ID_TASKBAR_ACRYLIC => ctx.core.set_taskbar_mode(if taskbar == TaskbarMode::Acrylic {
            TaskbarMode::Off
        } else {
            TaskbarMode::Acrylic
        }),
        ID_OVERLAY => crate::nvidia::opt_out(),
        ID_QUIT => {
            let _ = ctx.app_tx.send(AppEvent::Quit);
        }
        _ => {}
    }
}

unsafe fn delete_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        ..Default::default()
    };
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
}

unsafe fn add_icon(hwnd: HWND) {
    // Prefer the app icon embedded in the exe (assets/app.rc, resource id 1).
    let mut icon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
    if let Ok(hmod) = GetModuleHandleW(None) {
        if let Ok(loaded) = LoadImageW(
            Some(windows::Win32::Foundation::HINSTANCE(hmod.0)),
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            16,
            16,
            LR_DEFAULTCOLOR,
        ) {
            icon = HICON(loaded.0);
        }
    }
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    let tip: Vec<u16> = "Dynamic Engine".encode_utf16().collect();
    nid.szTip[..tip.len()].copy_from_slice(&tip);
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);
}

fn taskbar_created_msg() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

unsafe extern "system" fn tray_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TRAY {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayCtx;
        if !ptr.is_null() {
            let ctx = &*ptr;
            let mouse = (lparam.0 as u32) & 0xFFFF;
            match mouse {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    let _ = ctx.app_tx.send(AppEvent::ShowLibrary);
                }
                WM_RBUTTONUP => show_menu(hwnd, ctx),
                _ => {}
            }
        }
        return LRESULT(0);
    }
    if msg == WM_SHOW_LIBRARY {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayCtx;
        if !ptr.is_null() {
            let _ = (*ptr).app_tx.send(AppEvent::ShowLibrary);
        }
        return LRESULT(0);
    }
    // Explorer restarted and recreated the taskbar: put our icon back.
    let created = taskbar_created_msg();
    if created != 0 && msg == created {
        add_icon(hwnd);
        return LRESULT(0);
    }
    if msg == WM_CLOSE {
        delete_icon(hwnd);
        PostQuitMessage(0);
        return LRESULT(0);
    }
    let _ = wparam;
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Brings the already-running instance's library window to the front.
/// Retries briefly because the tray window is created late in startup.
pub fn show_existing() -> bool {
    for _ in 0..80 {
        if let Ok(hwnd) = unsafe { FindWindowW(TRAY_CLASS, TRAY_TITLE) } {
            if !hwnd.0.is_null() {
                unsafe {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                    if pid != 0 {
                        let _ = AllowSetForegroundWindow(pid);
                    }
                    let _ = PostMessageW(Some(hwnd), WM_SHOW_LIBRARY, WPARAM(0), LPARAM(0));
                }
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

pub fn spawn(core: Arc<AppCore>, app_tx: Sender<AppEvent>) -> TrayHandle {
    let (hwnd_tx, hwnd_rx) = std::sync::mpsc::channel::<isize>();
    let _ = std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || unsafe {
            let ctx = Box::into_raw(Box::new(TrayCtx { core, app_tx }));
            let hinstance = GetModuleHandleW(None).map(|h| h.into()).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(tray_wndproc),
                hInstance: hinstance,
                lpszClassName: TRAY_CLASS,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
            let hwnd = match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                TRAY_CLASS,
                TRAY_TITLE,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            ) {
                Ok(h) => h,
                Err(_) => {
                    drop(Box::from_raw(ctx));
                    let _ = hwnd_tx.send(0);
                    return;
                }
            };
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx as isize);
            add_icon(hwnd);

            let _ = hwnd_tx.send(hwnd.0 as isize);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            drop(Box::from_raw(ctx));
        });

    let hwnd = hwnd_rx.recv_timeout(Duration::from_secs(2)).unwrap_or(0);
    TrayHandle { hwnd }
}
