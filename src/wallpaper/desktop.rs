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
use std::num::NonZeroIsize;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKind {
    WorkerWChild,
    ProgmanChild,
    ClassicWorkerW,
    Progman,
}

#[derive(Clone, Copy, Debug)]
pub struct Host {
    pub hwnd: HWND,
    pub kind: HostKind,
    pub behind: Option<HWND>,
}

pub fn host_alive(host: HWND) -> bool {
    unsafe { IsWindow(Some(host)).as_bool() }
}

/// Parent HWND for the next Slint window created on this thread (0 = top-level).
/// Desktop clock/widgets are created as native children from birth so Windows
/// never registers a top-level title bar that DWM can leave behind after a
/// later reparent (the ghost "Dynamic Engine" strip on Win+D).
static SLINT_PARENT: AtomicIsize = AtomicIsize::new(0);

/// Runs `f` with the next Slint window parented to `parent` at creation.
pub fn with_slint_parent<T>(parent: Option<HWND>, f: impl FnOnce() -> T) -> T {
    SLINT_PARENT.store(parent.map_or(0, |h| h.0 as isize), Ordering::Relaxed);
    let out = f();
    SLINT_PARENT.store(0, Ordering::Relaxed);
    out
}

/// Winit window-attributes hook: child windows get the parent and no frame.
pub fn winit_attributes(
    attrs: slint::winit_030::winit::window::WindowAttributes,
) -> slint::winit_030::winit::window::WindowAttributes {
    let Some(parent) = NonZeroIsize::new(SLINT_PARENT.load(Ordering::Relaxed)) else {
        return attrs;
    };
    let handle =
        slint::winit_030::winit::raw_window_handle::Win32WindowHandle::new(parent);
    let raw = slint::winit_030::winit::raw_window_handle::RawWindowHandle::Win32(handle);
    // Safety: only used for CreateWindowExW on this thread right now.
    unsafe {
        attrs
            .with_parent_window(Some(raw))
            .with_decorations(false)
    }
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

/// Finds the wallpaper host window. Our window is created as a child of it from the
/// start: a popup that gets reparented afterwards stays a DWM window, and Windows then
/// paints its accent border along the desktop edges.
pub fn find_host() -> Result<Host> {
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

        let (hwnd, kind, behind) = match defview {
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
        Ok(Host { hwnd, kind, behind })
    }
}

/// Restores the click-through layered child styles that winit overwrites when it
/// re-syncs its own window flags. Cheap enough to call from the existing timer;
/// returns true when it had to fix the window.
fn fix_ex_style(ex: isize) -> Option<isize> {
    let want = WS_EX_LAYERED.0 as isize
        | WS_EX_TRANSPARENT.0 as isize
        | WS_EX_NOACTIVATE.0 as isize
        | WS_EX_TOOLWINDOW.0 as isize;
    (ex & want != want).then(|| (ex | want) & !(WS_EX_APPWINDOW.0 as isize))
}

/// Adding WS_EX_LAYERED to a child window only works when the executable's
/// manifest declares a supportedOS (see assets/app.manifest); without it Windows
/// applies legacy compatibility shims and silently drops the bit.
pub fn keep_child_layered(hwnd: HWND) -> bool {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let Some(new_ex) = fix_ex_style(ex) else {
            return false;
        };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
        let _ = SetLayeredWindowAttributes(
            hwnd,
            windows::Win32::Foundation::COLORREF(0),
            255,
            LWA_COLORKEY,
        );
        true
    }
}

/// Styles, sizes and shows `hwnd` (already a child of `host`) as the desktop layer.
pub fn place(hwnd: HWND, host: Host) -> Result<()> {
    unsafe {
        // A popup cannot be reparented as-is: turn it into a real child window.
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let new_style = (style & !(WS_POPUP.0 as isize)) | WS_CHILD.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);

        // Click-through, never activated, no taskbar entry.
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let mut new_ex = (ex | WS_EX_TRANSPARENT.0 as isize | WS_EX_NOACTIVATE.0 as isize | WS_EX_TOOLWINDOW.0 as isize)
            & !(WS_EX_APPWINDOW.0 as isize);
        // Children of Progman are only painted when layered.
        if matches!(host.kind, HostKind::ProgmanChild | HostKind::Progman) {
            new_ex |= WS_EX_LAYERED.0 as isize;
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
        if matches!(host.kind, HostKind::ProgmanChild | HostKind::Progman) {
            let _ = SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA);
        }

        // Position relative to the host's client area so we cover the whole virtual screen.
        let mut host_rect = RECT::default();
        let _ = GetWindowRect(host.hwnd, &mut host_rect);
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        // Always bottom of the host's child stack: the desktop clock and widgets
        // are siblings parented into the same host and must stay above the
        // wallpaper regardless of which window attached first.
        SetWindowPos(
            hwnd,
            Some(HWND_BOTTOM),
            vx - host_rect.left,
            vy - host_rect.top,
            vw,
            vh,
            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
        )
        .map_err(|e| anyhow!("SetWindowPos failed: {e}"))?;
        Ok(())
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

/// A fullscreen application in front of the desktop, such as a game. The wallpaper then
/// stops decoding and presenting: it is invisible anyway, and its presents would still
/// be counted by the GPU driver's overlay as the desktop's frame rate.
pub fn fullscreen_app_in_front() -> bool {
    unsafe {
        let front = GetForegroundWindow();
        if front.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(front, Some(&mut pid));
        if pid == std::process::id() {
            return false;
        }
        // Shell surfaces such as "Windows Input Experience" are cloaked or
        // transparent and cover the screen without hiding the desktop.
        if window_cloaked(front) || !IsWindowVisible(front).as_bool() {
            return false;
        }
        let mut class = [0u16; 64];
        let len = GetClassNameW(front, &mut class).max(0) as usize;
        // The shell's own windows cover the screen without any application being fullscreen.
        if matches!(
            String::from_utf16_lossy(&class[..len]).as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd"
        ) {
            return false;
        }
        let monitor = MonitorFromWindow(front, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return false;
        }
        let mut window = RECT::default();
        if GetWindowRect(front, &mut window).is_err() {
            return false;
        }
        covers(window, info.rcMonitor)
    }
}

/// True for DWM-cloaked windows (other virtual desktops, shell helpers that are
/// "visible" to Win32 but not actually drawn on this desktop).
fn window_cloaked(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

/// The window reaches every edge of its monitor.
fn covers(window: RECT, monitor: RECT) -> bool {
    window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_declares_supported_os_for_layered_children() {
        // Without a supportedOS manifest entry Windows drops WS_EX_LAYERED on child windows.
        assert!(include_str!("../../assets/app.manifest").contains("supportedOS"));
    }

    #[test]
    fn layered_child_styles_are_restored_once() {
        // winit's bare popup style: only WS_EX_ACCEPTFILES survived.
        let want = (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0) as isize;
        let fixed = fix_ex_style(0x10 | WS_EX_APPWINDOW.0 as isize).unwrap();
        assert_eq!(fixed, want | 0x10);
        assert_eq!(fix_ex_style(fixed), None);
    }

    #[test]
    fn slint_parent_only_applies_while_creating() {
        let dummy = HWND(1 as *mut std::ffi::c_void);
        with_slint_parent(Some(dummy), || {
            assert_eq!(SLINT_PARENT.load(Ordering::Relaxed), 1);
        });
        assert_eq!(SLINT_PARENT.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn only_a_window_that_reaches_every_edge_is_fullscreen() {
        let monitor = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(covers(monitor, monitor));
        // maximized, taskbar still visible
        assert!(!covers(RECT { bottom: 1040, ..monitor }, monitor));
        // edge to edge but with an invisible border hanging outside
        assert!(covers(RECT { left: -8, top: -8, right: 1928, bottom: 1088 }, monitor));
    }
}
