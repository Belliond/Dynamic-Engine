//! Dynamic Island / file shelf.
//!
//! Slint renders the pill, while this module owns the native behaviour on the
//! island HWND: hover expand/collapse, OLE drop-in (IDropTarget), drag-out
//! (IDataObject + IDropSource + DoDragDrop), click-to-reveal and right-click menu.

use crate::app::{display_name, AppCore, AppEvent};
use crate::{IslandWindow};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{implement, w, BOOL, HRESULT, PCWSTR, Ref};
use windows::Win32::Foundation::{
    DV_E_FORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
    E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, GlobalFree, HWND, LPARAM, LRESULT,
    OLE_E_ADVISENOTSUPPORTED, OLE_E_NOCONNECTION, POINT, POINTL, RECT, S_OK, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Com::{
    IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, FORMATETC, STGMEDIUM,
    STGMEDIUM_0, DATADIR_GET, DVASPECT_CONTENT, TYMED_HGLOBAL,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, RegisterDragDrop,
    ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK,
    DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{
    DefSubclassProc, DragQueryFileW, ILFree, RemoveWindowSubclass, SHCreateStdEnumFmtEtc,
    SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW, SetWindowSubclass, DROPFILES,
    HDROP,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::WindowsAndMessaging::*;

// Geometry mirrored in ui/island.slint.
const COMPACT_W: f32 = 264.0;
const COMPACT_H: f32 = 40.0;
const EXPAND_W: f32 = 380.0;
const PAD: f32 = 6.0;
const HEADER_H: f32 = 38.0;
const ROW_H: f32 = 36.0;
const MORE_H: f32 = 22.0;
const EMPTY_H: f32 = 36.0;
const FOOTER_H: f32 = 36.0;
const MAX_VISIBLE: usize = 5;
const TOP_MARGIN: f32 = 8.0;
const COLLAPSE_DELAY: Duration = Duration::from_millis(450);
const TIMER_MS: u64 = 80;
const SUBCLASS_ID: usize = 1;

const MENU_OPEN: u32 = 1;
const MENU_CLEAR: u32 = 2;
const MENU_HIDE: u32 = 3;
const MENU_QUIT: u32 = 4;

#[derive(Clone, Copy, Default)]
struct Layout {
    expanded: bool,
    origin_x: i32,
    origin_y: i32,
    width: f32,
    height: f32,
    scale: f32,
    visible: usize,
}

#[derive(Clone, Default, PartialEq)]
struct Applied {
    expanded: bool,
    drag_over: bool,
    count: i32,
    hidden: i32,
    names: Vec<SharedString>,
    width: f32,
    height: f32,
    origin_x: i32,
    origin_y: i32,
    scale_bits: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClickAction {
    Reveal(usize),
    Remove(usize),
    ClearAll,
}

#[derive(Clone, Copy)]
struct Pending {
    action: ClickAction,
    start: POINT,
}

struct IslandCtx {
    core: Arc<AppCore>,
    app_tx: Sender<AppEvent>,
    /// Native HWND once Slint has created the window (0 before that).
    hwnd: Cell<isize>,
    drop_target: RefCell<Option<IDropTarget>>,
    layout: Cell<Layout>,
    expanded: Cell<bool>,
    drag_over: Cell<bool>,
    visible: Cell<bool>,
    last_inside: Cell<Option<Instant>>,
    pending: RefCell<Option<Pending>>,
    dragging: Cell<bool>,
    applied: RefCell<Applied>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn primary_work_area() -> (i32, i32, i32, i32) {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            (
                mi.rcWork.left,
                mi.rcWork.top,
                mi.rcWork.right - mi.rcWork.left,
                mi.rcWork.bottom - mi.rcWork.top,
            )
        } else {
            (
                0,
                0,
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
            )
        }
    }
}

fn reveal_in_explorer(path: &str) {
    let w = wide(path);
    unsafe {
        let mut pidl: *mut ITEMIDLIST = ptr::null_mut();
        let parsed = SHParseDisplayName(
            PCWSTR(w.as_ptr()),
            None::<&windows::Win32::System::Com::IBindCtx>,
            &mut pidl,
            0,
            None,
        )
        .is_ok()
            && !pidl.is_null();
        if parsed {
            let _ = SHOpenFolderAndSelectItems(pidl, None, 0);
            ILFree(Some(pidl));
        } else {
            let params = format!("/select,\"{path}\"");
            let params_w = wide(&params);
            let _ = ShellExecuteW(
                None,
                w!("open"),
                w!("explorer.exe"),
                PCWSTR(params_w.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }
}

impl IslandCtx {
    fn new(core: Arc<AppCore>, app_tx: Sender<AppEvent>) -> Self {
        Self {
            core,
            app_tx,
            hwnd: Cell::new(0),
            drop_target: RefCell::new(None),
            layout: Cell::new(Layout::default()),
            expanded: Cell::new(false),
            drag_over: Cell::new(false),
            visible: Cell::new(true),
            last_inside: Cell::new(None),
            pending: RefCell::new(None),
            dragging: Cell::new(false),
            applied: RefCell::new(Applied::default()),
        }
    }

    fn native_hwnd(&self) -> HWND {
        HWND(self.hwnd.get() as *mut c_void)
    }

    /// Attaches the native subclass and OLE drop target once Slint has created
    /// the window (the HWND only exists after the event loop has spun once).
    fn ensure_attached(self: &Arc<Self>, window: &IslandWindow) -> bool {
        if self.hwnd.get() != 0 {
            return true;
        }
        let Some(hwnd) = crate::ui::hwnd_of(&window.window()) else {
            return false;
        };
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let new_ex = (ex | WS_EX_TOOLWINDOW.0 as isize | WS_EX_NOACTIVATE.0 as isize)
                & !(WS_EX_APPWINDOW.0 as isize);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            let refdata = Arc::as_ptr(self) as usize;
            if !SetWindowSubclass(hwnd, Some(island_subclass), SUBCLASS_ID, refdata).as_bool() {
                eprintln!("Dynamic Engine: SetWindowSubclass failed for island");
                return false;
            }
            let target: IDropTarget = IslandDropTarget { ctx: self.clone() }.into();
            // winit registers its own drop target on every window; replace it with ours.
            let _ = RevokeDragDrop(hwnd);
            match RegisterDragDrop(hwnd, &target) {
                Ok(()) => {
                    *self.drop_target.borrow_mut() = Some(target);
                }
                Err(e) => eprintln!("Dynamic Engine: RegisterDragDrop failed: {e}"),
            }
            self.hwnd.set(hwnd.0 as isize);
        }
        true
    }

    fn hit_action(&self, pt: POINT) -> Option<ClickAction> {
        let l = self.layout.get();
        if !l.expanded || l.scale <= 0.0 {
            return None;
        }
        let x = (pt.x - l.origin_x) as f32 / l.scale;
        let y = (pt.y - l.origin_y) as f32 / l.scale;
        if x < PAD || x > l.width - PAD {
            return None;
        }
        let rows_top = PAD + HEADER_H;
        let rows_bottom = rows_top + l.visible as f32 * ROW_H;
        if l.visible > 0 && y >= rows_top && y < rows_bottom {
            let idx = ((y - rows_top) / ROW_H) as usize;
            if idx < l.visible {
                if x >= l.width - PAD - 6.0 - 26.0 {
                    return Some(ClickAction::Remove(idx));
                }
                return Some(ClickAction::Reveal(idx));
            }
        }
        let footer_top = l.height - PAD - FOOTER_H;
        if y >= footer_top && y <= l.height - PAD {
            return Some(ClickAction::ClearAll);
        }
        None
    }

    fn on_lbutton_down(&self) {
        if !self.layout.get().expanded {
            self.pending.replace(None);
            return;
        }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        let pending = self.hit_action(pt).map(|action| Pending { action, start: pt });
        if pending.is_some() {
            unsafe {
                let _ = SetCapture(self.native_hwnd());
            }
        }
        self.pending.replace(pending);
    }

    fn on_mouse_move(&self, wparam: WPARAM) {
        if self.dragging.get() || (wparam.0 & MK_LBUTTON.0 as usize) == 0 {
            return;
        }
        let Some(pending) = *self.pending.borrow() else {
            return;
        };
        let ClickAction::Reveal(index) = pending.action else {
            return;
        };
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        let dx = (pt.x - pending.start.x).abs();
        let dy = (pt.y - pending.start.y).abs();
        let (tx, ty) = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
        if dx < tx && dy < ty {
            return;
        }
        let (_, paths) = self.core.shelf_snapshot();
        let Some(path) = paths.get(index).cloned() else {
            self.pending.replace(None);
            return;
        };
        self.pending.replace(None);
        self.dragging.set(true);
        let data: IDataObject = ShelfDrag { paths: vec![path.clone()] }.into();
        let source: IDropSource = ShelfDrag { paths: vec![path] }.into();
        let mut effect = DROPEFFECT_NONE;
        unsafe {
            let _ = DoDragDrop(
                &data,
                &source,
                DROPEFFECT_COPY | DROPEFFECT_LINK,
                &mut effect,
            );
        }
        self.dragging.set(false);
        self.core.touch_shelf();
        self.last_inside.set(Some(Instant::now()));
    }

    fn on_lbutton_up(&self) {
        let Some(pending) = self.pending.borrow_mut().take() else {
            return;
        };
        if self.dragging.get() {
            return;
        }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        if self.hit_action(pt) != Some(pending.action) {
            return;
        }
        match pending.action {
            ClickAction::Reveal(index) => {
                let (_, paths) = self.core.shelf_snapshot();
                if let Some(path) = paths.get(index) {
                    self.core.touch_shelf();
                    reveal_in_explorer(path);
                }
            }
            ClickAction::Remove(index) => self.core.remove_shelf(index),
            ClickAction::ClearAll => self.core.clear_shelf(),
        }
    }

    unsafe fn append_menu(menu: HMENU, id: u32, text: &str) {
        let w = wide(text);
        let _ = AppendMenuW(menu, MF_STRING, id as usize, PCWSTR(w.as_ptr()));
    }

    fn on_rbutton_up(&self) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            Self::append_menu(menu, MENU_OPEN, "Open Dynamic Engine");
            if self.core.shelf_snapshot().0 > 0 {
                Self::append_menu(menu, MENU_CLEAR, "Clear shelf");
            }
            Self::append_menu(menu, MENU_HIDE, "Hide Dynamic Island");
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            Self::append_menu(menu, MENU_QUIT, "Quit Dynamic Engine");

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.native_hwnd());
            let cmd = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                None,
                self.native_hwnd(),
                None,
            )
            .0 as u32;
            let _ = PostMessageW(Some(self.native_hwnd()), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);

            match cmd {
                MENU_OPEN => {
                    let _ = self.app_tx.send(AppEvent::ShowLibrary);
                }
                MENU_CLEAR => self.core.clear_shelf(),
                MENU_HIDE => self.core.set_island_enabled(false),
                MENU_QUIT => {
                    let _ = self.app_tx.send(AppEvent::Quit);
                }
                _ => {}
            }
        }
    }

    fn tick(self: &Arc<Self>, window: &IslandWindow) {
        let enabled = self
            .core
            .settings
            .lock()
            .map(|s| s.island_enabled)
            .unwrap_or(true);
        if !enabled {
            if self.visible.get() {
                let _ = window.hide();
                self.visible.set(false);
            }
            self.expanded.set(false);
            self.drag_over.set(false);
            self.pending.replace(None);
            self.last_inside.set(None);
            return;
        }
        if !self.visible.get() {
            let _ = window.show();
            self.visible.set(true);
            self.last_inside.set(Some(Instant::now()));
        }
        if !self.ensure_attached(window) {
            return;
        }

        self.core.tick_shelf();
        let (total, paths) = self.core.shelf_snapshot();
        let now = Instant::now();

        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        let mut rect = RECT::default();
        let _ = unsafe { GetWindowRect(self.native_hwnd(), &mut rect) };
        let inside = pt.x >= rect.left && pt.x < rect.right && pt.y >= rect.top && pt.y < rect.bottom;
        let hover = inside || self.drag_over.get();
        if hover {
            self.last_inside.set(Some(now));
            if !self.expanded.get() {
                self.expanded.set(true);
            }
        } else if self.expanded.get() && self.pending.borrow().is_none() && !self.dragging.get() {
            let elapsed = self
                .last_inside
                .get()
                .map(|t| now.saturating_duration_since(t))
                .unwrap_or_default();
            if elapsed >= COLLAPSE_DELAY {
                self.expanded.set(false);
            }
        }

        let expanded = self.expanded.get();
        let visible = total.min(MAX_VISIBLE);
        let hidden = total - visible;
        let names: Vec<SharedString> = paths
            .iter()
            .take(visible)
            .map(|p| SharedString::from(display_name(p)))
            .collect();
        let content_h = if total == 0 {
            EMPTY_H
        } else {
            visible as f32 * ROW_H + if hidden > 0 { MORE_H } else { 0.0 }
        };
        let width = if expanded { EXPAND_W } else { COMPACT_W };
        let height = if expanded {
            PAD + HEADER_H + content_h + FOOTER_H + PAD
        } else {
            COMPACT_H
        };
        let scale = window.window().scale_factor().max(0.25);
        let (wx, wy, ww, _) = primary_work_area();
        let width_px = (width * scale).round() as i32;
        let x = wx + (ww - width_px) / 2;
        let y = wy + (TOP_MARGIN * scale).round() as i32;

        let desired = Applied {
            expanded,
            drag_over: self.drag_over.get(),
            count: total as i32,
            hidden: hidden as i32,
            names,
            width,
            height,
            origin_x: x,
            origin_y: y,
            scale_bits: scale.to_bits(),
        };
        let changed = *self.applied.borrow() != desired;
        if changed {
            window.set_expanded(desired.expanded);
            window.set_drag_over(desired.drag_over);
            window.set_count(desired.count);
            window.set_hidden_count(desired.hidden);
            window.set_names(ModelRc::new(VecModel::from(desired.names.clone())));
            window.set_win_width(desired.width);
            window.set_win_height(desired.height);
            let w_px = (desired.width * scale).round().max(1.0) as u32;
            let h_px = (desired.height * scale).round().max(1.0) as u32;
            window
                .window()
                .set_size(slint::PhysicalSize::new(w_px, h_px));
            window
                .window()
                .set_position(slint::PhysicalPosition::new(desired.origin_x, desired.origin_y));
            *self.applied.borrow_mut() = desired;
        }
        self.layout.set(Layout {
            expanded,
            origin_x: x,
            origin_y: y,
            width,
            height,
            scale,
            visible,
        });
    }
}

unsafe extern "system" fn island_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    refdata: usize,
) -> LRESULT {
    let ctx = &*(refdata as *const IslandCtx);
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            ctx.on_lbutton_down();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            ctx.on_mouse_move(wparam);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            ctx.on_lbutton_up();
            let _ = ReleaseCapture();
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // Capture lost (drag started in another app, window hidden, ...): a stale
            // pending click would otherwise block the shelf from collapsing forever.
            ctx.pending.replace(None);
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_RBUTTONUP => {
            ctx.on_rbutton_up();
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(island_subclass), SUBCLASS_ID);
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        _ => DefSubclassProc(hwnd, msg, wparam, lparam),
    }
}

fn hdrop_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn hdrop_medium(paths: &[String]) -> windows::core::Result<STGMEDIUM> {
    let mut data: Vec<u16> = Vec::new();
    for p in paths {
        data.extend(p.encode_utf16());
        data.push(0);
    }
    data.push(0);
    let header = DROPFILES {
        pFiles: std::mem::size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: BOOL(0),
        fWide: BOOL(1),
    };
    let header_size = std::mem::size_of::<DROPFILES>();
    let total = header_size + data.len() * 2;
    unsafe {
        let hglobal = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total)?;
        let p = GlobalLock(hglobal) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(hglobal));
            return Err(E_OUTOFMEMORY.into());
        }
        ptr::write_unaligned(p as *mut DROPFILES, header);
        ptr::copy_nonoverlapping(data.as_ptr() as *const u8, p.add(header_size), data.len() * 2);
        let _ = GlobalUnlock(hglobal);
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: hglobal },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }
}

#[implement(IDataObject, IDropSource)]
struct ShelfDrag {
    paths: Vec<String>,
}

impl IDataObject_Impl for ShelfDrag_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        if pformatetcin.is_null() {
            return Err(E_INVALIDARG.into());
        }
        if self.QueryGetData(pformatetcin) != S_OK {
            return Err(DV_E_FORMATETC.into());
        }
        hdrop_medium(&self.paths)
    }

    fn GetDataHere(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *mut STGMEDIUM,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if pformatetc.is_null() {
            return E_INVALIDARG;
        }
        let f = unsafe { &*pformatetc };
        let matches = f.cfFormat == CF_HDROP.0
            && f.dwAspect == DVASPECT_CONTENT.0
            && f.lindex == -1
            && (f.tymed & TYMED_HGLOBAL.0 as u32) != 0;
        if matches {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        _pformatectin: *const FORMATETC,
        _pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        E_NOTIMPL
    }

    fn SetData(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *const STGMEDIUM,
        _frelease: BOOL,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let fmt = hdrop_format();
        unsafe { SHCreateStdEnumFmtEtc(&[fmt]) }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Ref<IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _dwconnection: u32) -> windows::core::Result<()> {
        Err(OLE_E_NOCONNECTION.into())
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

impl IDropSource_Impl for ShelfDrag_Impl {
    fn QueryContinueDrag(
        &self,
        fescapepressed: BOOL,
        grfkeystate: MODIFIERKEYS_FLAGS,
    ) -> HRESULT {
        if fescapepressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if (grfkeystate.0 & MK_LBUTTON.0) == 0 {
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

unsafe fn extract_hdrop_paths(data: &IDataObject) -> Option<Vec<String>> {
    let fmt = hdrop_format();
    let mut medium = data.GetData(&fmt).ok()?;
    let hdrop = HDROP(medium.u.hGlobal.0);
    let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
    let mut paths = Vec::new();
    for i in 0..count {
        let len = DragQueryFileW(hdrop, i, None) as usize;
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; len + 1];
        let copied = DragQueryFileW(hdrop, i, Some(buf.as_mut_slice())) as usize;
        if copied > 0 {
            paths.push(String::from_utf16_lossy(&buf[..copied]));
        }
    }
    ReleaseStgMedium(&mut medium);
    Some(paths)
}

#[implement(IDropTarget)]
struct IslandDropTarget {
    ctx: Arc<IslandCtx>,
}

impl IDropTarget_Impl for IslandDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<IDataObject>,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe {
            let accept = match (pdataobj.as_ref(), pdweffect.is_null()) {
                (Some(data), false) => data.QueryGetData(&hdrop_format()) == S_OK,
                _ => false,
            };
            if accept {
                self.ctx.drag_over.set(true);
                self.ctx.last_inside.set(Some(Instant::now()));
                *pdweffect = DROPEFFECT_COPY;
            } else {
                self.ctx.drag_over.set(false);
                if !pdweffect.is_null() {
                    *pdweffect = DROPEFFECT_NONE;
                }
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        unsafe {
            if !pdweffect.is_null() {
                if self.ctx.drag_over.get() {
                    self.ctx.last_inside.set(Some(Instant::now()));
                    *pdweffect = DROPEFFECT_COPY;
                } else {
                    *pdweffect = DROPEFFECT_NONE;
                }
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.ctx.drag_over.set(false);
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Ref<IDataObject>,
        _grfkeystate: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.ctx.drag_over.set(false);
        let added = match pdataobj.as_ref() {
            Some(data) => match unsafe { extract_hdrop_paths(data) } {
                Some(paths) => self.ctx.core.add_shelf_paths(paths),
                None => 0,
            },
            None => 0,
        };
        unsafe {
            if !pdweffect.is_null() {
                *pdweffect = if added > 0 {
                    DROPEFFECT_COPY
                } else {
                    DROPEFFECT_NONE
                };
            }
        }
        Ok(())
    }
}

pub struct Island {
    window: IslandWindow,
    ctx: Arc<IslandCtx>,
    _timer: Timer,
}

impl Drop for Island {
    fn drop(&mut self) {
        let hwnd = self.ctx.native_hwnd();
        if !hwnd.0.is_null() {
            unsafe {
                let _ = RevokeDragDrop(hwnd);
                let _ = RemoveWindowSubclass(hwnd, Some(island_subclass), SUBCLASS_ID);
            }
        }
        // Break the ctx -> drop target -> ctx cycle.
        let _ = self.ctx.drop_target.borrow_mut().take();
        let _ = self.window.hide();
    }
}

impl Island {
    pub fn new(core: Arc<AppCore>, app_tx: Sender<AppEvent>) -> anyhow::Result<Self> {
        let window = IslandWindow::new()?;
        window.show()?;
        let ctx = Arc::new(IslandCtx::new(core.clone(), app_tx));

        if !core.settings.lock().unwrap().island_enabled {
            let _ = window.hide();
            ctx.visible.set(false);
        }

        let weak = window.as_weak();
        let tick_ctx = ctx.clone();
        let timer = Timer::default();
        timer.start(
            TimerMode::Repeated,
            Duration::from_millis(TIMER_MS),
            move || {
                if let Some(w) = weak.upgrade() {
                    tick_ctx.tick(&w);
                }
            },
        );

        Ok(Self {
            window,
            ctx,
            _timer: timer,
        })
    }
}
