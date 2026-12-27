//! Injected into explorer.exe to restyle the Windows 11 taskbar XAML background.
//! Loaded by a WH_CALLWNDPROC hook; `CallWndProc` starts the XAML diagnostics
//! connection, and `DllGetClassObject` hands our TAP site to XAML diagnostics.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use windows::core::{w, HRESULT, GUID, HSTRING, IUnknown, PCWSTR};
use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GetProcAddress, LoadLibraryExW,
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, RegisterWaitForSingleObject, PROCESS_SYNCHRONIZE,
    UnregisterWait, WT_EXECUTEONLYONCE,
};
use windows::Win32::System::WinRT::{RoActivateInstance, RoGetActivationFactory};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetAncestor, PostMessageW, RegisterWindowMessageW, GA_PARENT, WM_NCDESTROY,
};

#[link(name = "oleaut32")]
extern "system" {
    fn SysAllocString(psz: *const u16) -> *mut c_void;
    fn SysFreeString(bstr: *mut c_void);
}

const CLSID_TAPSITE: GUID = GUID::from_u128(0x2f4d36a7_8f1e_4e5a_9f41_8b6e3a7d9c25);
const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
const IID_ICLASSFACTORY: GUID = GUID::from_u128(0x00000001_0000_0000_c000_000000000046);
const IID_IOBJECTWITHSITE: GUID = GUID::from_u128(0xfc4801a3_2ba9_11cf_a229_00aa003d7352);
const IID_IVISUALTREESERVICECALLBACK: GUID =
    GUID::from_u128(0xaa7a8931_80e4_4fec_8f3b_553f87b4966e);
const IID_IVISUALTREESERVICECALLBACK2: GUID =
    GUID::from_u128(0xbad9eb88_ae77_4397_b948_5fa2db0a19ea);
const IID_IVISUALTREESERVICE2: GUID = GUID::from_u128(0x130f5136_ec43_4f61_89c7_9801a36d2e95);
const IID_IVISUALTREESERVICE3: GUID = GUID::from_u128(0x0e79c6e0_85a0_4be8_b41a_655cf1fd19bd);
const IID_IDESKTOPWINDOWXAMLSOURCE: GUID =
    GUID::from_u128(0xd585bfe1_00ff_51be_ba1d_a1329956ea0a);
const IID_IDESKTOPWINDOWXAMLSOURCENATIVE: GUID =
    GUID::from_u128(0x3cbcf1bf_2f76_4e9c_96ab_e84b37972554);
const IID_IUIELEMENT: GUID = GUID::from_u128(0x676d0be9_b65c_41c6_ba40_58cf87f201c1);
const IID_IUIELEMENT10: GUID = GUID::from_u128(0xd531c629_ad2c_5f6b_adcf_fb87287d18d7);
const IID_ISHAPE: GUID = GUID::from_u128(0x786f2b75_9aa0_454d_ae06_a2466e37c832);
const IID_ISOLIDCOLORBRUSH: GUID = GUID::from_u128(0x9d850850_66f3_48df_9a8f_824bd5e070af);
const IID_IACRYLICBRUSH: GUID = GUID::from_u128(0x79bbcf4e_cd66_4f1b_a8b6_cd6d2977c18d);
const IID_IACRYLICBRUSH2: GUID = GUID::from_u128(0xc9645383_b19e_5ac0_86ff_3d90506dbcda);
const IID_IACRYLICBRUSH_FACTORY: GUID = GUID::from_u128(0x81a32568_f6cc_4013_8363_928ae23b7a61);
const IID_IBRUSH: GUID = GUID::from_u128(0x8806a321_1e06_422c_a1cc_01696559e021);
const IID_IPROPERTYVALUE_STATICS: GUID = GUID::from_u128(0x629bdbc8_d932_4ff4_96b9_8d96c5c1e858);
const S_OK: HRESULT = HRESULT(0);
const E_NOINTERFACE: HRESULT = HRESULT(0x80004002u32 as i32);
const E_POINTER: HRESULT = HRESULT(0x80004003u32 as i32);
const E_FAIL: HRESULT = HRESULT(0x80004005u32 as i32);
const CLASS_E_CLASSNOTAVAILABLE: HRESULT = HRESULT(0x80040111u32 as i32);
const CLASS_E_NOAGGREGATION: HRESULT = HRESULT(0x80040110u32 as i32);
const E_ILLEGAL_METHOD_CALL: HRESULT = HRESULT(0x8000000Eu32 as i32);

type QiFn = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
type AddRefFn = unsafe extern "system" fn(*mut c_void) -> u32;
type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
type GetterFn = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;

#[repr(C)]
struct Base6 {
    qi: QiFn,
    addref: AddRefFn,
    release: ReleaseFn,
    get_iids: usize,
    get_class: usize,
    get_trust: usize,
}

#[repr(C)]
struct IShapeVtbl {
    base: Base6,
    fill: GetterFn,
    set_fill: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IUIElement10Vtbl {
    base: Base6,
    actual_offset: usize,
    actual_size: usize,
    xaml_root: GetterFn,
}

#[repr(C)]
struct IXamlRootVtbl {
    base: Base6,
    content: GetterFn,
}

#[repr(C)]
struct IDesktopWindowXamlSourceVtbl {
    base: Base6,
    content: GetterFn,
}

#[repr(C)]
struct ISolidColorBrushVtbl {
    base: Base6,
    color: usize,
    set_color: unsafe extern "system" fn(*mut c_void, WinColor) -> HRESULT,
}

#[repr(C)]
struct IAcrylicBrushFactoryVtbl {
    qi: QiFn,
    addref: AddRefFn,
    release: ReleaseFn,
    get_iids: usize,
    get_class: usize,
    get_trust: usize,
    create_instance: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT,
}

#[repr(C)]
struct IAcrylicBrushVtbl {
    base: Base6,
    background_source: usize,
    set_background_source: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
    tint_color: usize,
    set_tint_color: unsafe extern "system" fn(*mut c_void, WinColor) -> HRESULT,
    tint_opacity: usize,
    set_tint_opacity: unsafe extern "system" fn(*mut c_void, f64) -> HRESULT,
    transition: usize,
    set_transition: usize,
    fallback: usize,
    set_fallback: usize,
}

#[repr(C)]
struct IAcrylicBrush2Vtbl {
    base: Base6,
    tint_luminosity_opacity: usize,
    set_tint_luminosity_opacity: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IPropertyValueStaticsVtbl {
    base: Base6,
    create_empty: usize,
    create_u8: usize,
    create_i16: usize,
    create_u16: usize,
    create_i32: usize,
    create_u32: usize,
    create_i64: usize,
    create_u64: usize,
    create_single: usize,
    create_double: unsafe extern "system" fn(*mut c_void, f64, *mut *mut c_void) -> HRESULT,
}

/// `IVisualTreeService2` derives `IVisualTreeService` -> `IUnknown`. Layout per
/// `xamlom.h` (Windows SDK): IUnknown + 12 `IVisualTreeService` methods, then
/// `GetPropertyIndex`, `GetProperty`, `ReplaceResource`, `RenderTargetBitmap`.
#[repr(C)]
struct IVisualTreeService2Vtbl {
    qi: QiFn,
    addref: AddRefFn,
    release: ReleaseFn,
    advise: usize,
    unadvise: usize,
    get_enums: usize,
    create_instance: unsafe extern "system" fn(*mut c_void, *mut u16, *mut u16, *mut u64) -> HRESULT,
    get_property_values_chain: usize,
    set_property: unsafe extern "system" fn(*mut c_void, u64, u64, u32) -> HRESULT,
    clear_property: unsafe extern "system" fn(*mut c_void, u64, u32) -> HRESULT,
    get_collection_count: usize,
    get_collection_elements: usize,
    add_child: usize,
    remove_child: usize,
    clear_children: usize,
    get_property_index: unsafe extern "system" fn(*mut c_void, u64, PCWSTR, *mut u32) -> HRESULT,
    get_property: usize,
    replace_resource: usize,
    render_target_bitmap: usize,
}

#[repr(C)]
struct IDesktopWindowXamlSourceNativeVtbl {
    qi: QiFn,
    addref: AddRefFn,
    release: ReleaseFn,
    attach: usize,
    window_handle: unsafe extern "system" fn(*mut c_void, *mut HWND) -> HRESULT,
}

#[repr(C)]
struct IVisualTreeServiceVtbl {
    qi: QiFn,
    addref: AddRefFn,
    release: ReleaseFn,
    advise: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IXamlDiagnosticsVtbl {
    qi: QiFn,
    addref: AddRefFn,
    release: ReleaseFn,
    get_dispatcher: usize,
    get_ui_layer: usize,
    get_application: usize,
    get_inspectable_from_handle:
        unsafe extern "system" fn(*mut c_void, u64, *mut *mut c_void) -> HRESULT,
    get_handle_from_inspectable: usize,
    hit_test: usize,
    register_instance: usize,
    get_initialization_data: usize,
}

#[repr(C)]
struct SourceInfo {
    file_name: *mut u16,
    line_number: u32,
    column_number: u32,
    char_position: u32,
    hash: *mut u16,
}

#[repr(C)]
struct ParentChildRelation {
    parent: u64,
    child: u64,
    child_index: u32,
}

#[repr(C)]
struct VisualElement {
    handle: u64,
    src_info: SourceInfo,
    type_: *mut u16,
    name: *mut u16,
    num_children: u32,
}

#[repr(C)]
struct Callback2Vtbl {
    qi: QiFn,
    addref: AddRefFn,
    release: ReleaseFn,
    on_change: unsafe extern "system" fn(
        *mut c_void,
        ParentChildRelation,
        VisualElement,
        i32,
    ) -> HRESULT,
    on_state: unsafe extern "system" fn(*mut c_void, u64, i32, *const u16) -> HRESULT,
}

#[repr(C)]
struct ObjectWithSiteVtbl {
    qi: QiFn,
    addref: AddRefFn,
    release: ReleaseFn,
    set_site: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    get_site: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct ClassFactoryVtbl {
    qi: QiFn,
    addref: AddRefFn,
    release: ReleaseFn,
    create_instance: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const GUID,
        *mut *mut c_void,
    ) -> HRESULT,
    lock_server: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WinColor {
    a: u8,
    r: u8,
    g: u8,
    b: u8,
}

#[repr(C)]
struct ClassFactory {
    vtbl: *const ClassFactoryVtbl,
    refs: AtomicU32,
}

#[repr(C)]
struct TapSite {
    vtbl: *const ObjectWithSiteVtbl,
    refs: AtomicU32,
    site: Mutex<usize>,
}

#[repr(C)]
struct VisualTreeWatcher {
    vtbl: *const Callback2Vtbl,
    refs: AtomicU32,
    site: usize,
}

#[derive(Default, Clone, Copy)]
struct ControlInfo {
    shape: usize,
    handle: u64,
    original: usize,
    applied: usize,
    applied_packed: u32,
    applied_rgb: u32,
    applied_flags: u8,
}

#[derive(Default)]
struct TaskbarEntry {
    window: isize,
    frame: u64,
    background: ControlInfo,
    border: ControlInfo,
    floating_applied: bool,
}

#[derive(Default)]
struct State {
    sources: Vec<u64>,
    pending_frames: Vec<u64>,
    parents: Vec<(u64, u64)>,
    taskbars: Vec<(u64, TaskbarEntry)>,
    service2: usize,
}

fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE
        .get_or_init(|| Mutex::new(State::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn lock<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn log(msg: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("dynamic_engine_tap.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() % 100_000)
            .unwrap_or(0);
        let _ = writeln!(f, "[tap {} {ms}ms] {msg}", std::process::id());
    }
}

unsafe fn read_bstr(p: *mut u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while len < 1024 && *p.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
}

unsafe fn free_bstr(p: *mut u16) {
    if !p.is_null() {
        SysFreeString(p as *mut c_void);
    }
}

unsafe fn com_qi(obj: *mut c_void, iid: &GUID) -> Option<*mut c_void> {
    if obj.is_null() {
        return None;
    }
    let vtbl = *(obj as *const *const Base6);
    let mut out: *mut c_void = std::ptr::null_mut();
    let hr = ((*vtbl).qi)(obj, iid, &mut out);
    if hr.0 >= 0 && !out.is_null() {
        Some(out)
    } else {
        None
    }
}

unsafe fn com_addref(obj: *mut c_void) {
    if !obj.is_null() {
        let vtbl = *(obj as *const *const Base6);
        ((*vtbl).addref)(obj);
    }
}

unsafe fn com_release(obj: *mut c_void) {
    if !obj.is_null() {
        let vtbl = *(obj as *const *const Base6);
        ((*vtbl).release)(obj);
    }
}

unsafe fn get_inspectable(site: *mut c_void, handle: u64) -> Option<*mut c_void> {
    if site.is_null() {
        return None;
    }
    let vtbl = *(site as *const *const IXamlDiagnosticsVtbl);
    let mut insp: *mut c_void = std::ptr::null_mut();
    let hr = ((*vtbl).get_inspectable_from_handle)(site, handle, &mut insp);
    if hr.0 >= 0 && !insp.is_null() {
        Some(insp)
    } else {
        None
    }
}

/// Returns a normalised `IUIElement*` for `XamlRoot.Content()` of an element handle.
unsafe fn frame_root_ui(site: *mut c_void, handle: u64) -> Option<*mut c_void> {
    let insp = get_inspectable(site, handle)?;
    let ui10 = com_qi(insp, &IID_IUIELEMENT10);
    com_release(insp);
    let ui10 = ui10?;
    let vtbl = *(ui10 as *const *const IUIElement10Vtbl);
    let mut root: *mut c_void = std::ptr::null_mut();
    let hr = ((*vtbl).xaml_root)(ui10, &mut root);
    com_release(ui10);
    if hr.0 < 0 || root.is_null() {
        return None;
    }
    let xr_vtbl = *(root as *const *const IXamlRootVtbl);
    let mut content: *mut c_void = std::ptr::null_mut();
    let hr = ((*xr_vtbl).content)(root, &mut content);
    com_release(root);
    if hr.0 < 0 || content.is_null() {
        return None;
    }
    let ui = com_qi(content, &IID_IUIELEMENT);
    com_release(content);
    ui
}

unsafe fn source_root_ui(site: *mut c_void, handle: u64) -> Option<*mut c_void> {
    let insp = get_inspectable(site, handle)?;
    let src = com_qi(insp, &IID_IDESKTOPWINDOWXAMLSOURCE);
    com_release(insp);
    let src = src?;
    let vtbl = *(src as *const *const IDesktopWindowXamlSourceVtbl);
    let mut content: *mut c_void = std::ptr::null_mut();
    let hr = ((*vtbl).content)(src, &mut content);
    com_release(src);
    if hr.0 < 0 || content.is_null() {
        return None;
    }
    let ui = com_qi(content, &IID_IUIELEMENT);
    com_release(content);
    ui
}

unsafe fn source_window(site: *mut c_void, handle: u64) -> Option<HWND> {
    let insp = get_inspectable(site, handle)?;
    let native = com_qi(insp, &IID_IDESKTOPWINDOWXAMLSOURCENATIVE);
    com_release(insp);
    let native = native?;
    let vtbl = *(native as *const *const IDesktopWindowXamlSourceNativeVtbl);
    let mut hwnd = HWND::default();
    let hr = ((*vtbl).window_handle)(native, &mut hwnd);
    com_release(native);
    if hr.0 >= 0 && !hwnd.0.is_null() {
        Some(hwnd)
    } else {
        None
    }
}

static SUBCLASSED: Mutex<Vec<isize>> = Mutex::new(Vec::new());

unsafe fn ensure_subclass(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    let mut list = lock(&SUBCLASSED);
    if list.contains(&(hwnd.0 as isize)) {
        return;
    }
    if SetWindowSubclass(hwnd, Some(taskbar_subclass_proc), hwnd.0 as usize, 0).as_bool() {
        list.push(hwnd.0 as isize);
        log(&format!("subclassed taskbar {:?}", hwnd.0));
    }
}

#[repr(C)]
struct Watch {
    pid: u32,
    process: isize,
    wait: isize,
}

static WATCH: Mutex<Watch> = Mutex::new(Watch {
    pid: 0,
    process: 0,
    wait: 0,
});

static APPEARANCE_MSG: AtomicU32 = AtomicU32::new(0);

unsafe fn appearance_msg() -> u32 {
    let m = APPEARANCE_MSG.load(Ordering::Relaxed);
    if m != 0 {
        return m;
    }
    let m = RegisterWindowMessageW(w!("DynamicEngineTaskbarAppearance"));
    if m != 0 {
        APPEARANCE_MSG.store(m, Ordering::Relaxed);
    }
    m
}

unsafe extern "system" fn process_gone(_: *mut c_void, _: bool) {
    let msg = appearance_msg();
    if msg == 0 {
        return;
    }
    let hwnds: Vec<isize> = lock(&SUBCLASSED).clone();
    for h in hwnds {
        let _ = PostMessageW(
            Some(HWND(h as *mut c_void)),
            msg,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

unsafe fn ensure_watch(pid: u32) {
    if pid == 0 {
        return;
    }
    let mut w = lock(&WATCH);
    if w.pid == pid {
        return;
    }
    if w.wait != 0 {
        let _ = UnregisterWait(HANDLE(w.wait as *mut c_void));
    }
    if w.process != 0 {
        let _ = CloseHandle(HANDLE(w.process as *mut c_void));
    }
    w.pid = 0;
    w.wait = 0;
    w.process = 0;
    if let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
        let mut wait = HANDLE::default();
        if RegisterWaitForSingleObject(
            &mut wait,
            process,
            Some(process_gone),
            None,
            u32::MAX,
            WT_EXECUTEONLYONCE,
        )
        .is_ok()
        {
            w.pid = pid;
            w.process = process.0 as isize;
            w.wait = wait.0 as isize;
        } else {
            let _ = CloseHandle(process);
        }
    }
}

unsafe fn release_control(control: ControlInfo) {
    com_release(control.shape as *mut c_void);
    com_release(control.original as *mut c_void);
    com_release(control.applied as *mut c_void);
}

unsafe fn find_frame_parent(st: &State, start: u64) -> Option<u64> {
    let mut cur = start;
    for _ in 0..256 {
        if cur == 0 {
            return None;
        }
        if st.taskbars.iter().any(|(h, _)| *h == cur) {
            return Some(cur);
        }
        match st.parents.iter().rev().find(|(h, _)| *h == cur) {
            Some((_, p)) => {
                if *p == cur {
                    return None;
                }
                cur = *p;
            }
            None => return None,
        }
    }
    None
}

unsafe fn register_background(site: *mut c_void, frame: u64, shape_handle: u64) {
    let Some(insp) = get_inspectable(site, shape_handle) else {
        return;
    };
    let Some(shape) = com_qi(insp, &IID_ISHAPE) else {
        com_release(insp);
        return;
    };
    com_release(insp);
    let vtbl = *(shape as *const *const IShapeVtbl);
    let mut fill: *mut c_void = std::ptr::null_mut();
    let hr = ((*vtbl).fill)(shape, &mut fill);
    let original = if hr.0 >= 0 { fill } else { std::ptr::null_mut() };

    let mut inserted = false;
    let old = {
        let mut st = state();
        if let Some((_, tb)) = st.taskbars.iter_mut().find(|(h, _)| *h == frame) {
            let old = tb.background;
            tb.background = ControlInfo {
                shape: shape as usize,
                handle: shape_handle,
                original: original as usize,
                ..Default::default()
            };
            inserted = true;
            Some(old)
        } else {
            None
        }
    };
    if let Some(old) = old {
        release_control(old);
    }
    if inserted {
        log(&format!(
            "background registered for frame {frame:x}, has_original={}",
            !original.is_null()
        ));
    } else {
        com_release(shape);
        com_release(original);
    }
}

unsafe fn register_border(site: *mut c_void, frame: u64, shape_handle: u64) {
    let Some(insp) = get_inspectable(site, shape_handle) else {
        return;
    };
    let Some(shape) = com_qi(insp, &IID_ISHAPE) else {
        com_release(insp);
        return;
    };
    com_release(insp);
    let vtbl = *(shape as *const *const IShapeVtbl);
    let mut fill: *mut c_void = std::ptr::null_mut();
    let hr = ((*vtbl).fill)(shape, &mut fill);
    let original = if hr.0 >= 0 { fill } else { std::ptr::null_mut() };

    let mut inserted = false;
    let old = {
        let mut st = state();
        if let Some((_, tb)) = st.taskbars.iter_mut().find(|(h, _)| *h == frame) {
            let old = tb.border;
            tb.border = ControlInfo {
                shape: shape as usize,
                handle: shape_handle,
                original: original as usize,
                ..Default::default()
            };
            inserted = true;
            Some(old)
        } else {
            None
        }
    };
    if let Some(old) = old {
        release_control(old);
    }
    if inserted {
        log(&format!(
            "border registered for frame {frame:x}, has_original={}",
            !original.is_null()
        ));
    } else {
        com_release(shape);
        com_release(original);
    }
}

unsafe fn create_transparent_brush() -> Option<*mut c_void> {
    let class = HSTRING::from("Windows.UI.Xaml.Media.SolidColorBrush");
    let insp = RoActivateInstance(&class).ok()?;
    let solid = com_qi(insp.as_raw(), &IID_ISOLIDCOLORBRUSH);
    drop(insp);
    let solid = solid?;
    let vtbl = *(solid as *const *const ISolidColorBrushVtbl);
    let hr = ((*vtbl).set_color)(
        solid,
        WinColor {
            a: 0,
            r: 0,
            g: 0,
            b: 0,
        },
    );
    let brush = if hr.0 >= 0 {
        com_qi(solid, &IID_IBRUSH)
    } else {
        None
    };
    com_release(solid);
    brush
}

unsafe fn register_taskbar(frame: u64, xaml_window: HWND) {
    let taskbar_parent = GetAncestor(xaml_window, GA_PARENT);
    {
        let mut st = state();
        if let Some((_, tb)) = st.taskbars.iter_mut().find(|(h, _)| *h == frame) {
            tb.window = xaml_window.0 as isize;
            tb.frame = frame;
        } else {
            st.taskbars.push((
                frame,
                TaskbarEntry {
                    window: xaml_window.0 as isize,
                    frame,
                    background: ControlInfo::default(),
                    border: ControlInfo::default(),
                    floating_applied: false,
                },
            ));
        }
    }
    log(&format!(
        "taskbar registered frame={frame:x} xaml_hwnd={:?} parent={:?}",
        xaml_window.0, taskbar_parent.0
    ));
    if !taskbar_parent.0.is_null() {
        ensure_subclass(taskbar_parent);
    }
}

unsafe fn on_frame_added(watcher_site: *mut c_void, handle: u64) -> bool {
    let Some(root) = frame_root_ui(watcher_site, handle) else {
        log("taskbar frame without XamlRoot content");
        return false;
    };
    let sources: Vec<u64> = state().sources.clone();
    let mut matched: Option<u64> = None;
    for src_handle in sources {
        if let Some(src_root) = source_root_ui(watcher_site, src_handle) {
            let equal = src_root == root;
            com_release(src_root);
            if equal {
                matched = Some(src_handle);
                break;
            }
        }
    }
    com_release(root);
    let Some(src_handle) = matched else {
        let mut st = state();
        if !st.pending_frames.contains(&handle) {
            st.pending_frames.push(handle);
        }
        return false;
    };
    let Some(hwnd) = source_window(watcher_site, src_handle) else {
        log("matched taskbar source but no window handle");
        return false;
    };
    {
        let mut st = state();
        st.pending_frames.retain(|h| *h != handle);
    }
    register_taskbar(handle, hwnd);
    true
}

unsafe fn on_source_added(watcher_site: *mut c_void) {
    let pending: Vec<u64> = state().pending_frames.clone();
    for frame in pending {
        let _ = on_frame_added(watcher_site, frame);
    }
}

unsafe fn on_rectangle_added(
    watcher_site: *mut c_void,
    relation: ParentChildRelation,
    handle: u64,
    name: &str,
) {
    let is_fill = name == "BackgroundFill";
    let is_stroke = name == "BackgroundStroke";
    if !is_fill && !is_stroke {
        return;
    }
    let frame = {
        let st = state();
        find_frame_parent(&st, relation.parent)
    };
    let Some(frame) = frame else {
        return;
    };
    if is_fill {
        register_background(watcher_site, frame, handle);
    } else {
        register_border(watcher_site, frame, handle);
    }
}

/// Decodes the packed appearance `wparam`: `(mode, opacity, floating, border)`.
fn unpack_appearance_bits(packed: u32) -> (u32, i32, bool, bool) {
    let mode = packed & 0xF;
    let opacity = ((packed >> 4) & 0x7F) as i32;
    let floating = (packed >> 11) & 1 != 0;
    let border = (packed >> 12) & 1 != 0;
    (mode, opacity, floating, border)
}

/// Builds a WinRT `Color` from the host's `r | (g << 8) | (b << 16)` packing.
fn win_color_from_rgb(rgb: u32, a: u8) -> WinColor {
    WinColor {
        a,
        r: (rgb & 0xFF) as u8,
        g: ((rgb >> 8) & 0xFF) as u8,
        b: ((rgb >> 16) & 0xFF) as u8,
    }
}

/// Solid fill alpha matching `taskbar::effective_alpha` on the host side.
fn effective_alpha(mode: u32, opacity: i32) -> u8 {
    let pct = match mode {
        1 => opacity.clamp(0, 15),
        4 => return 240,
        2 | 3 => opacity.clamp(0, 100),
        _ => return 0,
    };
    ((pct as f64 / 100.0) * 255.0).round() as u8
}

/// `AcrylicBrush.TintLuminosityOpacity`: 0.0 for Blur, 0.85 for Acrylic.
fn acrylic_luminosity_values(mode: u32) -> f64 {
    if mode == 3 {
        0.85
    } else {
        0.0
    }
}

/// White border brush alpha: 41 when floating, 36 when docked.
fn border_alpha(floating: bool) -> u8 {
    if floating {
        41
    } else {
        36
    }
}

unsafe fn service2() -> Option<*mut c_void> {
    let st = state();
    if st.service2 != 0 {
        Some(st.service2 as *mut c_void)
    } else {
        None
    }
}

/// `IVisualTreeService2::CreateInstance(type, value)`; frees the BSTRs after the call.
unsafe fn xaml_create_instance(svc: *mut c_void, type_name: &str, value: &str) -> Option<u64> {
    let vtbl = *(svc as *const *const IVisualTreeService2Vtbl);
    let tn: Vec<u16> = type_name.encode_utf16().chain(std::iter::once(0)).collect();
    let tv: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let b_type = SysAllocString(tn.as_ptr());
    let b_value = SysAllocString(tv.as_ptr());
    let mut handle: u64 = 0;
    let hr = ((*vtbl).create_instance)(
        svc,
        b_type as *mut u16,
        b_value as *mut u16,
        &mut handle,
    );
    SysFreeString(b_type);
    SysFreeString(b_value);
    if hr.0 >= 0 && handle != 0 {
        Some(handle)
    } else {
        log(&format!(
            "floating create {type_name}={value} failed hr={:#x}",
            hr.0
        ));
        None
    }
}

/// Resolves `prop` on `target`, creates the value instance and sets the property.
unsafe fn xaml_set_property(
    svc: *mut c_void,
    target: u64,
    prop: PCWSTR,
    type_name: &str,
    value: &str,
    label: &str,
) {
    let vtbl = *(svc as *const *const IVisualTreeService2Vtbl);
    let mut idx: u32 = 0;
    let hr = ((*vtbl).get_property_index)(svc, target, prop, &mut idx);
    if hr.0 < 0 {
        log(&format!("floating {label} index failed hr={:#x}", hr.0));
        return;
    }
    let Some(instance) = xaml_create_instance(svc, type_name, value) else {
        return;
    };
    let hr = ((*vtbl).set_property)(svc, target, instance, idx);
    if hr.0 < 0 {
        log(&format!("floating {label} failed hr={:#x}", hr.0));
    }
}

unsafe fn xaml_clear_property(svc: *mut c_void, target: u64, prop: PCWSTR, label: &str) {
    let vtbl = *(svc as *const *const IVisualTreeService2Vtbl);
    let mut idx: u32 = 0;
    let hr = ((*vtbl).get_property_index)(svc, target, prop, &mut idx);
    if hr.0 < 0 {
        log(&format!("floating {label} index failed hr={:#x}", hr.0));
        return;
    }
    let hr = ((*vtbl).clear_property)(svc, target, idx);
    if hr.0 < 0 {
        log(&format!("floating {label} clear failed hr={:#x}", hr.0));
    }
}

/// Best-effort floating dock: frame margin/height and background corner radius.
unsafe fn apply_floating(frame: u64, shape_handle: u64, floating: bool) {
    let Some(svc) = service2() else {
        if floating {
            log("floating skipped: IVisualTreeService2 unavailable");
        }
        return;
    };
    if floating {
        xaml_set_property(svc, frame, w!("Margin"), "Windows.UI.Xaml.Thickness", "12,12,0,12", "Margin");
        xaml_set_property(svc, frame, w!("Height"), "System.Double", "64", "Height");
        if shape_handle != 0 {
            xaml_set_property(svc, shape_handle, w!("RadiusX"), "System.Double", "16", "RadiusX");
            xaml_set_property(svc, shape_handle, w!("RadiusY"), "System.Double", "16", "RadiusY");
        }
    } else {
        xaml_clear_property(svc, frame, w!("Margin"), "Margin");
        xaml_clear_property(svc, frame, w!("Height"), "Height");
        if shape_handle != 0 {
            xaml_clear_property(svc, shape_handle, w!("RadiusX"), "RadiusX");
            xaml_clear_property(svc, shape_handle, w!("RadiusY"), "RadiusY");
        }
    }
}

/// Creates `PropertyValue.CreateDouble(v)` through the WinRT activation factory.
unsafe fn create_double_inspectable(v: f64) -> Option<*mut c_void> {
    let class = HSTRING::from("Windows.Foundation.PropertyValue");
    let factory = RoGetActivationFactory::<IUnknown>(&class).ok()?;
    let statics = com_qi(factory.as_raw(), &IID_IPROPERTYVALUE_STATICS)?;
    drop(factory);
    let vtbl = *(statics as *const *const IPropertyValueStaticsVtbl);
    let mut out: *mut c_void = std::ptr::null_mut();
    let hr = ((*vtbl).create_double)(statics, v, &mut out);
    com_release(statics);
    if hr.0 >= 0 && !out.is_null() {
        Some(out)
    } else {
        None
    }
}

/// Builds an `AcrylicBrush` for Blur (mode 2) or Acrylic (mode 3).
unsafe fn create_acrylic_brush(mode: u32, tint: WinColor, opacity: i32) -> Option<*mut c_void> {
    let class = HSTRING::from("Windows.UI.Xaml.Media.AcrylicBrush");
    let factory = match RoGetActivationFactory::<IUnknown>(&class) {
        Ok(f) => f,
        Err(e) => {
            log(&format!("RoGetActivationFactory(AcrylicBrush) failed: {e}"));
            return None;
        }
    };
    let factory_ptr = match com_qi(factory.as_raw(), &IID_IACRYLICBRUSH_FACTORY) {
        Some(p) => p,
        None => {
            log("QI IAcrylicBrushFactory failed");
            return None;
        }
    };
    drop(factory);
    let fv = *(factory_ptr as *const *const IAcrylicBrushFactoryVtbl);
    let mut acrylic: *mut c_void = std::ptr::null_mut();
    let mut inner: *mut c_void = std::ptr::null_mut();
    let hr = ((*fv).create_instance)(
        factory_ptr,
        std::ptr::null_mut(),
        &mut inner,
        &mut acrylic,
    );
    com_release(factory_ptr);
    if hr.0 < 0 || acrylic.is_null() {
        log(&format!("AcrylicBrush CreateInstance failed: {:#x}", hr.0));
        return None;
    }
    let raw = acrylic;
    let Some(brush) = com_qi(raw, &IID_IACRYLICBRUSH) else {
        log("QI IAcrylicBrush failed");
        com_release(raw);
        return None;
    };
    com_release(raw);
    let av = *(brush as *const *const IAcrylicBrushVtbl);
    let hr1 = ((*av).set_background_source)(brush, 1);
    let hr2 = ((*av).set_tint_color)(brush, tint);
    let hr3 = ((*av).set_tint_opacity)(brush, opacity as f64 / 100.0);
    if hr1.0 < 0 || hr2.0 < 0 || hr3.0 < 0 {
        log(&format!(
            "AcrylicBrush setup failed: {:#x} {:#x} {:#x}",
            hr1.0, hr2.0, hr3.0
        ));
        com_release(brush);
        return None;
    }
    // TintLuminosityOpacity lives on IAcrylicBrush2; failure keeps the tint.
    if let Some(brush2) = com_qi(brush, &IID_IACRYLICBRUSH2) {
        let bv = *(brush2 as *const *const IAcrylicBrush2Vtbl);
        let lum = acrylic_luminosity_values(mode);
        match create_double_inspectable(lum) {
            Some(insp) => {
                let hr = ((*bv).set_tint_luminosity_opacity)(brush2, insp);
                if hr.0 < 0 {
                    log(&format!("set_tint_luminosity_opacity failed: {:#x}", hr.0));
                }
                com_release(insp);
            }
            None => log("PropertyValue.CreateDouble failed"),
        }
        com_release(brush2);
    } else {
        log("QI IAcrylicBrush2 failed");
    }
    let out = com_qi(brush, &IID_IBRUSH);
    com_release(brush);
    out
}

/// Builds a `SolidColorBrush` with the given ARGB color.
unsafe fn create_solid_brush(color: WinColor) -> Option<*mut c_void> {
    let class = HSTRING::from("Windows.UI.Xaml.Media.SolidColorBrush");
    let insp = RoActivateInstance(&class).ok()?;
    let solid = com_qi(insp.as_raw(), &IID_ISOLIDCOLORBRUSH);
    drop(insp);
    let solid = solid?;
    let vtbl = *(solid as *const *const ISolidColorBrushVtbl);
    let hr = ((*vtbl).set_color)(solid, color);
    let brush = if hr.0 >= 0 {
        com_qi(solid, &IID_IBRUSH)
    } else {
        None
    };
    com_release(solid);
    brush
}

unsafe fn apply_message(taskbar: HWND, packed: u32, rgb: u32, caller_pid: u32) -> isize {
    if caller_pid != 0 {
        ensure_watch(caller_pid);
    }
    let (mode, opacity, floating, border) = unpack_appearance_bits(packed);
    let targets: Vec<(u64, ControlInfo, ControlInfo, bool)> = {
        let st = state();
        st.taskbars
            .iter()
            .filter(|(_, tb)| {
                tb.background.shape != 0
                    && GetAncestor(HWND(tb.window as *mut c_void), GA_PARENT) == taskbar
            })
            .map(|(h, tb)| (*h, tb.background, tb.border, tb.floating_applied))
            .collect()
    };
    if targets.is_empty() {
        return 0;
    }
    let tint = win_color_from_rgb(rgb, 255);
    let mut success = false;

    for (frame, control, border_info, floating_applied) in targets {
        // ---- Border ----
        if border_info.shape != 0 {
            let bshape = border_info.shape as *mut c_void;
            let bvtbl = *(bshape as *const *const IShapeVtbl);
            if mode == 0 {
                if border_info.applied != 0 && border_info.original != 0 {
                    let hr = ((*bvtbl).set_fill)(bshape, border_info.original as *mut c_void);
                    if hr.0 >= 0 {
                        let old = {
                            let mut st = state();
                            if let Some((_, tb)) =
                                st.taskbars.iter_mut().find(|(h, _)| *h == frame)
                            {
                                let old = tb.border.applied;
                                tb.border.applied = 0;
                                tb.border.applied_flags = 0;
                                Some(old)
                            } else {
                                None
                            }
                        };
                        if let Some(old) = old {
                            com_release(old as *mut c_void);
                        }
                    }
                }
            } else {
                let want = border; // packed border bit
                let was_brush = border_info.applied != 0 && (border_info.applied_flags & 2) != 0;
                let matches = border_info.applied != 0
                    && border_info.applied_flags & 2 != 0
                    && border_info.applied_packed == packed
                    && border_info.applied_rgb == rgb;
                if matches {
                    // Border already in the desired state.
                } else if want {
                    if let Some(brush) = create_solid_brush(WinColor {
                        a: border_alpha(floating),
                        r: 255,
                        g: 255,
                        b: 255,
                    }) {
                        let hr = ((*bvtbl).set_fill)(bshape, brush);
                        if hr.0 >= 0 {
                            let old = {
                                let mut st = state();
                                if let Some((_, tb)) =
                                    st.taskbars.iter_mut().find(|(h, _)| *h == frame)
                                {
                                    if tb.border.shape == border_info.shape {
                                        let old = tb.border.applied;
                                        tb.border.applied = brush as usize;
                                        tb.border.applied_packed = packed;
                                        tb.border.applied_rgb = rgb;
                                        tb.border.applied_flags |= 2;
                                        Some(old)
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                }
                            };
                            match old {
                                Some(old) => com_release(old as *mut c_void),
                                None => com_release(brush),
                            }
                        } else {
                            com_release(brush);
                        }
                    }
                } else if was_brush || border_info.applied == 0 {
                    // First apply (or border just turned off): Explorer's default
                    // hairline stroke stays visible through a clear taskbar unless
                    // it is replaced by a transparent brush.
                    if let Some(brush) = create_transparent_brush() {
                        let hr = ((*bvtbl).set_fill)(bshape, brush);
                        if hr.0 >= 0 {
                            let old = {
                                let mut st = state();
                                if let Some((_, tb)) =
                                    st.taskbars.iter_mut().find(|(h, _)| *h == frame)
                                {
                                    if tb.border.shape == border_info.shape {
                                        let old = tb.border.applied;
                                        tb.border.applied = brush as usize;
                                        tb.border.applied_packed = packed;
                                        tb.border.applied_rgb = rgb;
                                        tb.border.applied_flags &= !2;
                                        Some(old)
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                }
                            };
                            match old {
                                Some(old) => com_release(old as *mut c_void),
                                None => com_release(brush),
                            }
                        } else {
                            com_release(brush);
                        }
                    }
                }
            }
        }

        let shape = control.shape as *mut c_void;
        let vtbl = *(shape as *const *const IShapeVtbl);

        // ---- Restore (mode 0) ----
        if mode == 0 {
            if control.applied != 0 && control.original != 0 {
                let hr = ((*vtbl).set_fill)(shape, control.original as *mut c_void);
                if hr.0 >= 0 {
                    let old = {
                        let mut st = state();
                        if let Some((_, tb)) =
                            st.taskbars.iter_mut().find(|(h, _)| *h == frame)
                        {
                            let old = tb.background.applied;
                            tb.background.applied = 0;
                            tb.background.applied_packed = 0;
                            tb.background.applied_rgb = 0;
                            tb.background.applied_flags = 0;
                            tb.floating_applied = false;
                            Some(old)
                        } else {
                            None
                        }
                    };
                    if let Some(old) = old {
                        com_release(old as *mut c_void);
                    }
                    success = true;
                }
            } else {
                success = true;
            }
            if floating_applied {
                apply_floating(frame, control.handle, false);
                let mut st = state();
                if let Some((_, tb)) = st.taskbars.iter_mut().find(|(h, _)| *h == frame) {
                    tb.floating_applied = false;
                }
            }
            continue;
        }

        // ---- Background fill ----
        let same = control.applied != 0
            && control.applied_packed == packed
            && control.applied_rgb == rgb;
        if same {
            success = true;
        } else {
            let mut original = control.original;
            if original == 0 {
                let mut fill: *mut c_void = std::ptr::null_mut();
                let hr = ((*vtbl).fill)(shape, &mut fill);
                if hr.0 >= 0 && !fill.is_null() {
                    let mut stored = false;
                    {
                        let mut st = state();
                        if let Some((_, tb)) = st.taskbars.iter_mut().find(|(h, _)| *h == frame) {
                            if tb.background.shape == control.shape && tb.background.original == 0 {
                                tb.background.original = fill as usize;
                                stored = true;
                            }
                        }
                    }
                    if stored {
                        original = fill as usize;
                    } else {
                        com_release(fill);
                    }
                }
            }
            if original == 0 {
                continue;
            }

            // Extra pointer guard: skip only if the same brush is already installed.
            let mut current: *mut c_void = std::ptr::null_mut();
            let hr = ((*vtbl).fill)(shape, &mut current);
            if hr.0 >= 0 && !current.is_null() {
                let same_ptr = control.applied != 0
                    && current == control.applied as *mut c_void
                    && same;
                com_release(current);
                if same_ptr {
                    success = true;
                    continue;
                }
            } else if !current.is_null() {
                com_release(current);
            }

            let brush = match mode {
                2 | 3 => match create_acrylic_brush(mode, tint, opacity) {
                    Some(b) => Some(b),
                    None => {
                        // Safe fallback: solid tint at opacity%.
                        log("acrylic unavailable, falling back to solid brush");
                        create_solid_brush(win_color_from_rgb(rgb, effective_alpha(mode, opacity)))
                    }
                },
                _ => create_solid_brush(win_color_from_rgb(rgb, effective_alpha(mode, opacity))),
            };
            let Some(brush) = brush else {
                log("creating IBrush failed");
                continue;
            };
            let hr = ((*vtbl).set_fill)(shape, brush);
            if hr.0 < 0 {
                log(&format!("SetFill failed {:#x}", hr.0));
                com_release(brush);
                continue;
            }
            let replaced = {
                let mut st = state();
                if let Some((_, tb)) = st.taskbars.iter_mut().find(|(h, _)| *h == frame) {
                    if tb.background.shape == control.shape {
                        let old = tb.background.applied;
                        tb.background.applied = brush as usize;
                        tb.background.applied_packed = packed;
                        tb.background.applied_rgb = rgb;
                        tb.background.applied_flags |= 1;
                        if tb.background.original == 0 {
                            tb.background.original = original;
                        }
                        Some(old)
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            match replaced {
                Some(old) => {
                    com_release(old as *mut c_void);
                    success = true;
                }
                None => com_release(brush),
            }
        }

        // ---- Floating dock ----
        if floating != floating_applied {
            apply_floating(frame, control.handle, floating);
            let mut st = state();
            if let Some((_, tb)) = st.taskbars.iter_mut().find(|(h, _)| *h == frame) {
                tb.floating_applied = floating;
            }
        }
    }
    if success {
        1
    } else {
        0
    }
}
unsafe extern "system" fn taskbar_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _refdata: usize,
) -> LRESULT {
    let app_msg = appearance_msg();
    if app_msg != 0 && msg == app_msg {
        let packed = wparam.0 as u32;
        let lp = lparam.0 as u64;
        let color = lp as u32;
        let pid = (lp >> 32) as u32;
        let result = apply_message(hwnd, packed, color, pid);
        return LRESULT(result);
    }
    if msg == WM_NCDESTROY {
        lock(&SUBCLASSED).retain(|h| *h != hwnd.0 as isize);
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn watcher_on_change(
    this: *mut c_void,
    relation: ParentChildRelation,
    element: VisualElement,
    mutation: i32,
) -> HRESULT {
    let watcher = &*(this as *const VisualTreeWatcher);
    let site = watcher.site as *mut c_void;
    let type_s = read_bstr(element.type_);
    let name_s = read_bstr(element.name);
    free_bstr(element.src_info.file_name);
    free_bstr(element.src_info.hash);
    free_bstr(element.type_);
    free_bstr(element.name);
    let handle = element.handle;

    if mutation == 1 {
        let removed = {
            let mut st = state();
            st.sources.retain(|h| *h != handle);
            st.pending_frames.retain(|h| *h != handle);
            st.parents.retain(|(h, _)| *h != handle);
            if let Some(pos) = st.taskbars.iter().position(|(h, _)| *h == handle) {
                Some(st.taskbars.remove(pos).1)
            } else {
                None
            }
        };
        if let Some(tb) = removed {
            release_control(tb.background);
            release_control(tb.border);
        }
        return S_OK;
    }

    {
        let mut st = state();
        if handle != 0 {
            st.parents.push((handle, relation.parent));
        }
    }

    if type_s.ends_with("DesktopWindowXamlSource") {
        let added = {
            let mut st = state();
            if st.sources.contains(&handle) {
                false
            } else {
                st.sources.push(handle);
                true
            }
        };
        if added {
            on_source_added(site);
        }
    } else if type_s == "Taskbar.TaskbarFrame" {
        on_frame_added(site, handle);
    } else if type_s == "Windows.UI.Xaml.Shapes.Rectangle" || type_s == "Rectangle" {
        on_rectangle_added(site, relation, handle, &name_s);
    }
    S_OK
}

unsafe extern "system" fn watcher_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    let iid = *riid;
    if iid == IID_IUNKNOWN
        || iid == IID_IVISUALTREESERVICECALLBACK
        || iid == IID_IVISUALTREESERVICECALLBACK2
    {
        *ppv = this;
        watcher_addref(this);
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn watcher_addref(this: *mut c_void) -> u32 {
    let w = &*(this as *const VisualTreeWatcher);
    w.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn watcher_release(this: *mut c_void) -> u32 {
    let w = &*(this as *const VisualTreeWatcher);
    let prev = w.refs.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        drop(Box::from_raw(this as *mut VisualTreeWatcher));
        0
    } else {
        prev - 1
    }
}

static CALLBACK_VTBL: Callback2Vtbl = Callback2Vtbl {
    qi: watcher_qi,
    addref: watcher_addref,
    release: watcher_release,
    on_change: watcher_on_change,
    on_state: watcher_on_state,
};

unsafe extern "system" fn watcher_on_state(
    _: *mut c_void,
    _: u64,
    _: i32,
    _: *const u16,
) -> HRESULT {
    S_OK
}

unsafe fn start_watcher(site: *mut c_void) {
    com_addref(site);
    let watcher = Box::into_raw(Box::new(VisualTreeWatcher {
        vtbl: &CALLBACK_VTBL,
        refs: AtomicU32::new(1),
        site: site as usize,
    }));
    let site_addr = site as usize;
    let watcher_addr = watcher as usize;
    let _ = std::thread::Builder::new()
        .name("tap-advise".into())
        .spawn(move || {
            let site = site_addr as *mut c_void;
            let mut service: *mut c_void = std::ptr::null_mut();
            let hr = match com_qi(site, &IID_IVISUALTREESERVICE3) {
                Some(s) => {
                    service = s;
                    S_OK
                }
                None => E_NOINTERFACE,
            };
            if hr.0 < 0 || service.is_null() {
                log("QI IVisualTreeService3 failed");
                return;
            }
            // Cache IVisualTreeService2 for floating-dock property writes.
            if let Some(s2) = com_qi(service, &IID_IVISUALTREESERVICE2) {
                let mut st = state();
                if st.service2 == 0 {
                    st.service2 = s2 as usize;
                } else {
                    com_release(s2);
                }
            } else {
                log("QI IVisualTreeService2 failed");
            }
            let vtbl = *(service as *const *const IVisualTreeServiceVtbl);
            let hr = ((*vtbl).advise)(service, watcher_addr as *mut c_void);
            log(&format!("AdviseVisualTreeChange hr={:#x}", hr.0));
            com_release(service);
        });
}

unsafe extern "system" fn tapsite_set_site(this: *mut c_void, site: *mut c_void) -> HRESULT {
    let ts = &*(this as *const TapSite);
    let mut guard = lock(&ts.site);
    if site.is_null() {
        *guard = 0;
        return S_OK;
    }
    if *guard != 0 {
        return E_ILLEGAL_METHOD_CALL;
    }
    *guard = site as usize;
    drop(guard);
    log("TAPSite::SetSite");
    start_watcher(site);
    S_OK
}

unsafe extern "system" fn tapsite_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    let iid = *riid;
    if iid == IID_IUNKNOWN || iid == IID_IOBJECTWITHSITE {
        *ppv = this;
        tapsite_addref(this);
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn tapsite_addref(this: *mut c_void) -> u32 {
    let ts = &*(this as *const TapSite);
    ts.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn tapsite_release(this: *mut c_void) -> u32 {
    let ts = &*(this as *const TapSite);
    let prev = ts.refs.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        drop(Box::from_raw(this as *mut TapSite));
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn tapsite_get_site(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    let ts = &*(this as *const TapSite);
    let site = *lock(&ts.site);
    if site == 0 {
        return E_FAIL;
    }
    let vtbl = *(site as *const *const Base6);
    ((*vtbl).qi)(site as *mut c_void, riid, ppv)
}

static TAP_SITE_VTBL: ObjectWithSiteVtbl = ObjectWithSiteVtbl {
    qi: tapsite_qi,
    addref: tapsite_addref,
    release: tapsite_release,
    set_site: tapsite_set_site,
    get_site: tapsite_get_site,
};

unsafe extern "system" fn factory_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    let iid = *riid;
    if iid == IID_IUNKNOWN || iid == IID_ICLASSFACTORY {
        *ppv = this;
        factory_addref(this);
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn factory_addref(this: *mut c_void) -> u32 {
    let f = &*(this as *const ClassFactory);
    f.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn factory_release(this: *mut c_void) -> u32 {
    let f = &*(this as *const ClassFactory);
    let prev = f.refs.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        drop(Box::from_raw(this as *mut ClassFactory));
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn factory_create(
    _: *mut c_void,
    outer: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if !outer.is_null() {
        return CLASS_E_NOAGGREGATION;
    }
    if riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    let site = Box::into_raw(Box::new(TapSite {
        vtbl: &TAP_SITE_VTBL,
        refs: AtomicU32::new(1),
        site: Mutex::new(0),
    })) as *mut c_void;
    let hr = tapsite_qi(site, riid, ppv);
    tapsite_release(site);
    hr
}

unsafe extern "system" fn factory_lock(_: *mut c_void, _: i32) -> HRESULT {
    S_OK
}

static CLASS_FACTORY_VTBL: ClassFactoryVtbl = ClassFactoryVtbl {
    qi: factory_qi,
    addref: factory_addref,
    release: factory_release,
    create_instance: factory_create,
    lock_server: factory_lock,
};

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    if *rclsid != CLSID_TAPSITE {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory = Box::into_raw(Box::new(ClassFactory {
        vtbl: &CLASS_FACTORY_VTBL,
        refs: AtomicU32::new(1),
    })) as *mut c_void;
    let hr = factory_qi(factory, riid, ppv);
    factory_release(factory);
    hr
}

#[no_mangle]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    HRESULT(1) // S_FALSE: XAML diagnostics keeps this module pinned.
}

type InitXamlFn = unsafe extern "system" fn(
    *const u16,
    u32,
    *const u16,
    *const u16,
    GUID,
    *const u16,
) -> HRESULT;

unsafe fn install() -> bool {
    log("install start");
    let mut hmod = windows::Win32::Foundation::HMODULE::default();
    let addr = install as *const () as *const u16;
    if GetModuleHandleExW(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        PCWSTR(addr),
        &mut hmod,
    )
    .is_err()
    {
        log("GetModuleHandleExW failed");
        return false;
    }
    let mut buf = [0u16; 1024];
    let n = GetModuleFileNameW(Some(hmod), &mut buf) as usize;
    if n == 0 || n >= buf.len() {
        log("GetModuleFileNameW failed");
        return false;
    }
    let mut dll_path: Vec<u16> = buf[..n].to_vec();
    dll_path.push(0);
    log(&format!(
        "install path={}",
        String::from_utf16_lossy(&dll_path[..n])
    ));

    let wux = match LoadLibraryExW(w!("Windows.UI.Xaml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
    {
        Ok(h) => h,
        Err(_) => {
            log("LoadLibraryExW(Windows.UI.Xaml.dll) failed");
            return false;
        }
    };
    let proc = GetProcAddress(wux, windows::core::PCSTR(b"InitializeXamlDiagnosticsEx\0".as_ptr()));
    let ixde: InitXamlFn = match proc {
        Some(f) => std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            InitXamlFn,
        >(f),
        None => {
            log("GetProcAddress(InitializeXamlDiagnosticsEx) failed");
            return false;
        }
    };

    let pid = GetCurrentProcessId();
    // A call made before Explorer's XAML is ready can fail with E_NOTFOUND every
    // time on that DLL instance; the host re-hooks with a fresh load after timeout.
    let mut attempts = 0u32;
    while attempts < 20 {
        attempts += 1;
        let conn: Vec<u16> = format!("VisualDiagConnection{attempts}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let path = dll_path.clone();
        let hr = match std::thread::Builder::new()
            .name("tap-ixde".into())
            .spawn(move || ixde(conn.as_ptr(), pid, std::ptr::null(), path.as_ptr(), CLSID_TAPSITE, std::ptr::null()))
        {
            Ok(handle) => handle.join().unwrap_or(HRESULT(0x8000FFFFu32 as i32)),
            Err(_) => HRESULT(0x8000FFFFu32 as i32),
        };
        if hr.0 >= 0 {
            log(&format!("InitializeXamlDiagnosticsEx succeeded on attempt {attempts}"));
            return true;
        }
        if attempts == 1 || attempts % 10 == 0 {
            log(&format!(
                "InitializeXamlDiagnosticsEx attempt {attempts} hr={:#x}",
                hr.0
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    log("InitializeXamlDiagnosticsEx gave up");
    false
}

static INSTALL_STATE: AtomicU32 = AtomicU32::new(0);

#[no_mangle]
pub unsafe extern "system" fn CallWndProc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if ncode >= 0
        && INSTALL_STATE
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    {
        let _ = std::thread::Builder::new()
            .name("tap-install".into())
            .spawn(|| unsafe {
                if !install() {
                    INSTALL_STATE.store(0, Ordering::SeqCst);
                }
            });
    }
    CallNextHookEx(None, ncode, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpack_appearance_bits_decodes_all_fields() {
        // Clear (1), opacity 15, floating, border
        let packed = 1u32 | (15u32 << 4) | (1u32 << 11) | (1u32 << 12);
        assert_eq!(unpack_appearance_bits(packed), (1, 15, true, true));
        // Acrylic (3), opacity 50, docked, no border
        let packed = 3u32 | (50u32 << 4);
        assert_eq!(unpack_appearance_bits(packed), (3, 50, false, false));
        // Off restores regardless of leftover flags.
        let packed = 0u32 | (20u32 << 4) | (1u32 << 11);
        assert_eq!(unpack_appearance_bits(packed), (0, 20, true, false));
    }

    #[test]
    fn win_color_from_rgb_matches_packing() {
        let c = win_color_from_rgb(6 | (11 << 8) | (21 << 16), 255);
        assert_eq!((c.r, c.g, c.b, c.a), (6, 11, 21, 255));
        let white = win_color_from_rgb(0xFFFFFF, border_alpha(false));
        assert_eq!((white.r, white.g, white.b, white.a), (255, 255, 255, 36));
        let white_float = win_color_from_rgb(0xFFFFFF, border_alpha(true));
        assert_eq!(white_float.a, 41);
    }

    #[test]
    fn acrylic_luminosity_matches_mode() {
        assert_eq!(acrylic_luminosity_values(2), 0.0);
        assert_eq!(acrylic_luminosity_values(3), 0.85);
    }

    #[test]
    fn effective_alpha_matches_host_formula() {
        assert_eq!(effective_alpha(1, 10), 26);
        assert_eq!(effective_alpha(1, 15), 38);
        assert_eq!(effective_alpha(4, 0), 240);
        assert_eq!(effective_alpha(2, 28), 71);
        assert_eq!(effective_alpha(3, 50), 128);
        assert_eq!(effective_alpha(0, 50), 0);
    }
}