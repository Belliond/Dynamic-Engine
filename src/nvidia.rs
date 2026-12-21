//! Tells NVIDIA's driver that this process is not a game.
//!
//! The overlay's FPS counter counts every `Present`, and a wallpaper behind the
//! desktop icons cannot reach the screen any other way (GDI and DirectComposition
//! are both dead inside `Progman`), so it reports the wallpaper's frame rate
//! instead of `N/A`. The driver does have a per-application flag for this, the one
//! NVIDIA Profile Inspector shows as `0x809D5F60`; writing it needs administrator
//! rights, which is why this is a tray action rather than something that runs at
//! startup. NVAPI ships in the driver, so there is nothing to install, and a
//! machine without an NVIDIA driver simply fails every call.

use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;
use windows::core::{s, w, PCWSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const OVERLAY_FLAGS: u32 = 0x809D_5F60;
const OVERLAY_OFF: u32 = 0x1000_0000;
const HELPER_ARG: &str = "--nvidia-overlay-optout";

// Structure versions from NVAPI's nvapi.h.
const SETTING_VER: u32 = 77856;
const APPLICATION_VER: u32 = 282636;
const PROFILE_VER: u32 = 69652;
// nvapi_interface.h
const ID_INITIALIZE: u32 = 0x0150_e828;
const ID_UNLOAD: u32 = 0xd22b_dd7e;
const ID_CREATE_SESSION: u32 = 0x0694_d52e;
const ID_DESTROY_SESSION: u32 = 0xdad9_cff8;
const ID_LOAD_SETTINGS: u32 = 0x375d_bd6b;
const ID_SAVE_SETTINGS: u32 = 0xfcbc_7e14;
const ID_CREATE_PROFILE: u32 = 0xcc17_6068;
const ID_FIND_PROFILE: u32 = 0x7e4a_9a0b;
const ID_CREATE_APPLICATION: u32 = 0x4347_a9de;
const ID_FIND_APPLICATION: u32 = 0xeee5_66b2;
const ID_SET_SETTING: u32 = 0x577d_d202;

type Name = [u16; 2048];

#[repr(C)]
struct Application {
    version: u32,
    is_predefined: u32,
    app_name: Name,
    user_friendly_name: Name,
    launcher: Name,
    file_in_folder: Name,
    bits: u32,
    command_line: Name,
}

#[repr(C)]
struct Profile {
    version: u32,
    profile_name: Name,
    gpu_support: u32,
    is_predefined: u32,
    num_of_apps: u32,
    num_of_settings: u32,
}

/// `NVDRS_SETTING`: both unions are only ever reached through their DWORD member.
#[repr(C)]
struct Setting {
    version: u32,
    setting_name: Name,
    setting_id: u32,
    setting_type: u32,
    setting_location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined_value: u32,
    _predefined: [u8; 4096],
    current_value: u32,
    _current: [u8; 4096],
}

// The driver writes through these structs, so a wrong size is memory corruption.
const _: () = {
    assert!(std::mem::size_of::<Application>() == 20492);
    assert!(std::mem::size_of::<Profile>() == 4116);
    assert!(std::mem::size_of::<Setting>() == 12320);
};

type QueryInterface = unsafe extern "system" fn(u32) -> *mut c_void;
type Status = unsafe extern "system" fn() -> i32;
type Session = unsafe extern "system" fn(*mut *mut c_void) -> i32;
type OneHandle = unsafe extern "system" fn(*mut c_void) -> i32;
type NewProfile = unsafe extern "system" fn(*mut c_void, *mut Profile, *mut *mut c_void) -> i32;
type FindProfileByName = unsafe extern "system" fn(*mut c_void, *mut u16, *mut *mut c_void) -> i32;
type AddApplication =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *mut Application) -> i32;
type FindApplicationByName =
    unsafe extern "system" fn(*mut c_void, *mut u16, *mut *mut c_void, *mut Application) -> i32;
type SetSetting = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut Setting) -> i32;

fn wide(text: &str) -> Name {
    let mut out = [0u16; 2048];
    for (slot, unit) in out.iter_mut().zip(text.encode_utf16()) {
        *slot = unit;
    }
    out
}

unsafe fn load() -> Option<QueryInterface> {
    let lib = LoadLibraryW(w!("nvapi64.dll")).ok()?;
    let query = GetProcAddress(lib, s!("nvapi_QueryInterface"))?;
    Some(std::mem::transmute::<_, QueryInterface>(query))
}

/// True when this process is only the elevated helper, which has now done its work.
pub fn run_helper() -> bool {
    if !std::env::args().any(|arg| arg == HELPER_ARG) {
        return false;
    }
    if unsafe { apply() } != 0 {
        eprintln!("nvidia: overlay opt-out failed");
    }
    true
}

/// Applies the setting, restarting this executable elevated when it needs to.
pub fn opt_out() {
    if unsafe { apply() } == 0 {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    unsafe { elevate(exe.as_os_str()) };
}

/// `0` once the driver stored the setting.
unsafe fn apply() -> i32 {
    let Ok(exe) = std::env::current_exe() else {
        return -1;
    };
    let Some(path) = exe.to_str().map(str::to_owned) else {
        return -1;
    };
    let Some(query) = load() else {
        return -1;
    };
    if query(ID_INITIALIZE).is_null() {
        return -1;
    }
    let initialize = std::mem::transmute::<_, Status>(query(ID_INITIALIZE));
    let unload = std::mem::transmute::<_, Status>(query(ID_UNLOAD));
    let create_session = std::mem::transmute::<_, Session>(query(ID_CREATE_SESSION));
    let destroy_session = std::mem::transmute::<_, OneHandle>(query(ID_DESTROY_SESSION));
    let load_settings = std::mem::transmute::<_, OneHandle>(query(ID_LOAD_SETTINGS));
    let save_settings = std::mem::transmute::<_, OneHandle>(query(ID_SAVE_SETTINGS));
    let create_profile = std::mem::transmute::<_, NewProfile>(query(ID_CREATE_PROFILE));
    let find_profile = std::mem::transmute::<_, FindProfileByName>(query(ID_FIND_PROFILE));
    let create_application =
        std::mem::transmute::<_, AddApplication>(query(ID_CREATE_APPLICATION));
    let find_application =
        std::mem::transmute::<_, FindApplicationByName>(query(ID_FIND_APPLICATION));
    let set_setting = std::mem::transmute::<_, SetSetting>(query(ID_SET_SETTING));

    let mut code = initialize();
    if code != 0 {
        return code;
    }
    let mut session = null_mut();
    code = create_session(&mut session);
    if code == 0 {
        code = load_settings(session);
    }
    if code != 0 {
        let _ = unload();
        return code;
    }

    let mut profile = null_mut();
    let mut found: Application = std::mem::zeroed();
    found.version = APPLICATION_VER;
    let mut name = wide(&path);
    code = find_application(session, name.as_mut_ptr(), &mut profile, &mut found);
    if code != 0 {
        // No profile of ours yet: make one, or reuse the one an earlier run made.
        let mut existing = null_mut();
        name = wide("Dynamic Engine");
        code = find_profile(session, name.as_mut_ptr(), &mut existing);
        if code == 0 {
            profile = existing;
        } else {
            let mut info: Profile = std::mem::zeroed();
            info.version = PROFILE_VER;
            info.profile_name = wide("Dynamic Engine");
            code = create_profile(session, &mut info, &mut profile);
            if code != 0 {
                let _ = destroy_session(session);
                let _ = unload();
                return code;
            }
        }
        let mut app: Application = std::mem::zeroed();
        app.version = APPLICATION_VER;
        app.app_name = wide(&path);
        code = create_application(session, profile, &mut app);
        if code != 0 {
            let _ = destroy_session(session);
            let _ = unload();
            return code;
        }
    }

    let mut setting: Setting = std::mem::zeroed();
    setting.version = SETTING_VER;
    setting.setting_id = OVERLAY_FLAGS;
    setting.current_value = OVERLAY_OFF;
    code = set_setting(session, profile, &mut setting);
    if code == 0 {
        code = save_settings(session);
    }
    let _ = destroy_session(session);
    let _ = unload();
    code
}

/// Starts this executable elevated; the helper above does the work and exits.
unsafe fn elevate(exe: &OsStr) {
    let exe: Vec<u16> = exe.encode_wide().chain(std::iter::once(0)).collect();
    let arg: Vec<u16> = HELPER_ARG.encode_utf16().chain(std::iter::once(0)).collect();
    let started = ShellExecuteW(
        None,
        w!("runas"),
        PCWSTR(exe.as_ptr()),
        PCWSTR(arg.as_ptr()),
        PCWSTR::null(),
        SW_HIDE,
    );
    if started.0 as isize <= 32 {
        eprintln!("nvidia: elevation refused ({})", started.0 as isize);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_fills_and_terminates() {
        let name = wide("abc");
        assert_eq!(&name[..4], &[97, 98, 99, 0]);
        assert!(name[4..].iter().all(|&unit| unit == 0));
    }
}