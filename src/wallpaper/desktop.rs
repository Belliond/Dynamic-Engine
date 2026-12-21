//! Parents our wallpaper window into the Windows desktop shell (behind the desktop icons).
//!
//! Two shell topologies exist:
//! - classic (Win10 / early Win11): `Progman` spawns a top-level `WorkerW` that hosts
//!   `SHELLDLL_DefView`; the `WorkerW` right behind it is the wallpaper layer.
//! - modern (Win11 24H2+): `SHELLDLL_DefView` stays inside `Progman` and a child `WorkerW`
//!   (or `Progman` itself) sits directly behind it.
//!
//! We never touch Explorer's windows: only our own window is reparented and resized.

use anyhow::{anyhow, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKind {
    WorkerWChild,
    ProgmanChild,
    ClassicWorkerW,
    Progman,
}

#[derive(Clone, Copy, Debug)]
pub struct Attached {
    pub host: HWND,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn host_alive(host: HWND) -> bool {
    unsafe { IsWindow(Some(host)).as_bool() }
}

unsafe fn find_defview_elsewhere() -> Option<HWND> {
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let out = lparam.0 as *mut Option<HWND>;
        if let Ok(child) = FindWindowExW(Some(hwnd), None, windows::core::w!("SHELLDLL_DefView"), PCWSTR::null()) {
            *out = Some(child);
            return windows::core::BOOL(0);
        }
        windows::core::BOOL(1)
    }
    let mut found: Option<HWND> = None;
    let _ = EnumWindows(Some(cb), LPARAM(&mut found as *mut _ as isize));
    found
}

/// Finds the wallpaper host window and reparents `hwnd` into it, sized to the virtual screen.
pub fn attach(hwnd: HWND) -> Result<Attached> {
    unsafe {
        let progman = FindWindowW(windows::core::w!("Progman"), PCWSTR::null())
            .map_err(|_| anyhow!("Progman window not found (Explorer not running?)"))?;

        // Ask Explorer to create the wallpaper WorkerW layer. Harmless if it already exists.
        let mut res = 0usize;
        let _ = SendMessageTimeoutW(progman, 0x052C, windows::Win32::Foundation::WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, Some(&mut res));
        let _ = SendMessageTimeoutW(progman, 0x052C, windows::Win32::Foundation::WPARAM(0), LPARAM(0), SMTO_NORMAL, 1000, Some(&mut res));

        let defview = FindWindowExW(Some(progman), None, windows::core::w!("SHELLDLL_DefView"), PCWSTR::null())
            .ok()
            .or_else(|| find_defview_elsewhere());

        let (host, kind, behind) = match defview {
            Some(defview) => {
                let parent = GetParent(defview).unwrap_or(progman);
                if parent == progman {
                    match FindWindowExW(Some(progman), None, windows::core::w!("WorkerW"), PCWSTR::null()) {
                        Ok(worker) => (worker, HostKind::WorkerWChild, None),
                        Err(_) => (progman, HostKind::ProgmanChild, Some(defview)),
                    }
                } else {
                    // classic layout: pick the top-level WorkerW right behind the icon host
                    match FindWindowExW(None, Some(parent), windows::core::w!("WorkerW"), PCWSTR::null()) {
                        Ok(worker) => (worker, HostKind::ClassicWorkerW, None),
                        Err(_) => (parent, HostKind::ClassicWorkerW, None),
                    }
                }
            }
            None => (progman, HostKind::Progman, None),
        };

        // A popup cannot be reparented as-is: turn it into a real child window.
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let new_style = (style & !(WS_POPUP.0 as isize)) | WS_CHILD.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);

        // Click-through, never activated, no taskbar entry.
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let mut new_ex = (ex | WS_EX_TRANSPARENT.0 as isize | WS_EX_NOACTIVATE.0 as isize | WS_EX_TOOLWINDOW.0 as isize)
            & !(WS_EX_APPWINDOW.0 as isize);
        // Children of Progman are only painted when layered.
        if matches!(kind, HostKind::ProgmanChild | HostKind::Progman) {
            new_ex |= WS_EX_LAYERED.0 as isize;
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
        if matches!(kind, HostKind::ProgmanChild | HostKind::Progman) {
            let _ = SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA);
        }

        SetParent(hwnd, Some(host)).map_err(|e| anyhow!("SetParent failed: {e}"))?;

        // Position relative to the host's client area so we cover the whole virtual screen.
        let mut host_rect = RECT::default();
        let _ = GetWindowRect(host, &mut host_rect);
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        SetWindowPos(
            hwnd,
            behind,
            vx - host_rect.left,
            vy - host_rect.top,
            vw,
            vh,
            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
        )
        .map_err(|e| anyhow!("SetWindowPos failed: {e}"))?;

        Ok(Attached { host })
    }
}

/// Virtual screen rectangle `(x, y, width, height)` in virtual-screen coordinates.
pub fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}

/// Detaches our window from the shell before it is destroyed.
pub fn detach(hwnd: HWND) {
    unsafe {
        let _ = SetParent(hwnd, None);
    }
}

#[allow(dead_code)]
fn _assert_wide_used() {
    let _ = wide("");
}
