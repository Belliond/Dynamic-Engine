//! Wallpaper engine thread: owns the desktop-hosted window, the D3D11 renderer and the
//! active media source. Communicates with the UI through a command channel + shared status.

pub mod desktop;
pub mod gif;
pub mod image;
pub mod renderer;
pub mod source;
pub mod video;

use crate::config::{Fit, Settings};
use anyhow::{anyhow, Result};
use renderer::{FrameData, Renderer};
use source::{Frame, Source};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Debug, Clone, PartialEq)]
pub enum EngineStatus {
    Stopped,
    Playing(String),
    Paused(String),
    Error(String),
}

#[derive(Debug, Clone)]
pub enum EngineCommand {
    SetWallpaper(Option<String>),
    SetPaused(bool),
    SetFit(Fit),
    Shutdown,
}

pub struct EngineHandle {
    pub tx: Sender<EngineCommand>,
    pub status: Arc<Mutex<EngineStatus>>,
    pub join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

const CLASS_NAME: &str = "DynamicEngineWallpaper";

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn create_window(parent: HWND) -> Result<HWND> {
    unsafe {
        static REGISTERED: Once = Once::new();
        REGISTERED.call_once(|| {
            let class_w = Box::leak(wide(CLASS_NAME).into_boxed_slice());
            let hinstance: HINSTANCE = GetModuleHandleW(None).map(|h| h.into()).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance,
                lpszClassName: PCWSTR(class_w.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        let hinstance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class_w = wide(CLASS_NAME);
        let (vx, vy, vw, vh) = desktop::virtual_screen();
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            PCWSTR(class_w.as_ptr()),
            windows::core::w!("Dynamic Engine Wallpaper"),
            // Child from birth: a reparented popup keeps its DWM accent border.
            WS_CHILD,
            vx,
            vy,
            vw,
            vh,
            Some(parent),
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| anyhow!("CreateWindowExW failed: {e}"))?;
        Ok(hwnd)
    }
}

/// The private working set, the same number Task Manager shows: memory that is ours
/// alone. The total working set also counts DLL pages shared with other processes
/// (the graphics driver's, the ones the NVIDIA overlay injects), which made the
/// figure in the panel read noticeably higher than Task Manager.
pub fn current_ram_mb() -> f64 {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2};
    unsafe {
        let mut counters = PROCESS_MEMORY_COUNTERS_EX2::default();
        let ok = K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters as *mut _ as *mut _,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        );
        if ok.as_bool() {
            counters.PrivateWorkingSetSize as f64 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

struct Engine {
    status: Arc<Mutex<EngineStatus>>,
    hwnd: Option<HWND>,
    attached: Option<desktop::Host>,
    renderer: Option<Renderer>,
    source: Option<Source>,
    active_path: Option<String>,
    fit: Fit,
    paused: bool,
    dirty: bool,
    last_heartbeat: Instant,
    last_error: Option<String>,
    /// When the fullscreen check runs again, and what it found last time.
    fullscreen_check: Instant,
    fullscreen: bool,
}

impl Engine {
    fn new(status: Arc<Mutex<EngineStatus>>, settings: &Settings) -> Self {
        Self {
            status,
            hwnd: None,
            attached: None,
            renderer: None,
            source: None,
            active_path: None,
            fit: settings.fit,
            paused: settings.paused,
            dirty: true,
            last_heartbeat: Instant::now() - Duration::from_secs(10),
            last_error: None,
            fullscreen_check: Instant::now(),
            fullscreen: false,
        }
    }

    fn set_status(&self, s: EngineStatus) {
        if let Ok(mut guard) = self.status.lock() {
            *guard = s;
        }
    }

    fn refresh_status(&self) {
        if let Some(err) = &self.last_error {
            self.set_status(EngineStatus::Error(err.clone()));
            return;
        }
        match &self.active_path {
            None => self.set_status(EngineStatus::Stopped),
            Some(p) if self.paused => self.set_status(EngineStatus::Paused(p.clone())),
            Some(p) => self.set_status(EngineStatus::Playing(p.clone())),
        }
    }

    fn ensure_window(&mut self) {
        if self.hwnd.is_some() {
            return;
        }
        // (Re)create window, renderer and attach to the shell.
        self.renderer = None;
        self.attached = None;
        let host = match desktop::find_host() {
            Ok(h) => h,
            Err(e) => {
                self.last_error = Some(e.to_string());
                self.refresh_status();
                return;
            }
        };
        let hwnd = match create_window(host.hwnd) {
            Ok(h) => h,
            Err(e) => {
                self.last_error = Some(format!("window: {e}"));
                self.refresh_status();
                return;
            }
        };
        self.hwnd = Some(hwnd);
        if let Err(e) = desktop::place(hwnd, host) {
            // Drop the half-built window so the next tick retries instead of
            // seeing a live HWND with no renderer attached.
            let _ = unsafe { DestroyWindow(hwnd) };
            self.hwnd = None;
            self.last_error = Some(format!("desktop attach: {e}"));
            self.refresh_status();
            return;
        }
        self.attached = Some(host);
        let (_, _, vw, vh) = desktop::virtual_screen();
        match Renderer::new(hwnd, vw as u32, vh as u32) {
            Ok(mut r) => {
                r.set_fit(self.fit);
                self.renderer = Some(r);
            }
            Err(e) => {
                let _ = unsafe { DestroyWindow(hwnd) };
                self.hwnd = None;
                self.attached = None;
                self.last_error = Some(format!("renderer: {e}"));
                self.refresh_status();
                return;
            }
        }
        // Reload the source so its first frame is uploaded into the fresh renderer.
        let path = self.active_path.clone();
        self.source = None;
        self.last_error = None;
        if let Some(p) = path {
            self.load_source(p);
        } else {
            self.dirty = true;
        }
        self.refresh_status();
    }

    fn heartbeat(&mut self) {
        if self.last_heartbeat.elapsed() < Duration::from_millis(1000) {
            return;
        }
        self.last_heartbeat = Instant::now();
        // One liveness probe per second: our own window can die with Explorer, and
        // probing every tick is a syscall per loop iteration for nothing.
        if let Some(h) = self.hwnd {
            if !unsafe { IsWindow(Some(h)).as_bool() } {
                self.hwnd = None;
                self.attached = None;
            }
        }
        if let Some(a) = self.attached {
            if !desktop::host_alive(a.hwnd) {
                // Explorer restarted: our child died with its parent, so drop the handle
                // and let ensure_window() rebuild it.
                self.hwnd = None;
                self.attached = None;
            }
        }
        // Screen size change (resolution / monitor plugged in)
        if let Some(r) = &mut self.renderer {
            let (_, _, vw, vh) = desktop::virtual_screen();
            if (vw as u32, vh as u32) != r.screen_size() {
                r.resize(vw as u32, vh as u32);
                if let (Some(h), Some(a)) = (self.hwnd, self.attached) {
                    let _ = desktop::place(h, a);
                    self.dirty = true;
                }
            }
        }
    }

    fn load_source(&mut self, path: String) {
        self.source = None;
        if let Some(r) = &mut self.renderer {
            r.clear();
        }
        let Some(device) = self.renderer.as_ref().map(|r| r.device().clone()) else {
            self.last_error = Some("renderer unavailable".into());
            self.refresh_status();
            return;
        };
        match Source::open(&path, &device) {
            Ok(src) => {
                self.source = Some(src);
                self.last_error = None;
                self.dirty = true;
            }
            Err(e) => {
                self.source = None;
                self.last_error = Some(e.to_string());
                self.dirty = true;
            }
        }
        self.refresh_status();
    }

    fn set_wallpaper(&mut self, path: Option<String>) {
        self.active_path = path.clone();
        match path {
            None => {
                self.source = None;
                if let Some(r) = &mut self.renderer {
                    r.clear();
                }
                self.last_error = None;
                self.dirty = true;
                self.refresh_status();
            }
            Some(p) => self.load_source(p),
        }
    }

    fn tick(&mut self) {
        self.heartbeat();
        self.ensure_window();
        if self.suspended() {
            return;
        }
        if self.paused {
            return;
        }
        let mut uploaded = false;
        let mut upload_recovered = false;
        if let (Some(renderer), Some(src)) = (self.renderer.as_mut(), self.source.as_mut()) {
            // At most one decoded frame per tick: a decoder texture may be reused
            // by the decoder as soon as the next sample is read, so it has to be
            // blitted before we ask for another one.
            if let Some(frame) = src.update() {
                let result = match &frame {
                    Frame::Rgba { data, width, height } => renderer.upload(&FrameData::Rgba {
                        data,
                        width: *width,
                        height: *height,
                    }),
                    Frame::Nv12 { y, uv, width, height, y_stride, uv_stride } => renderer.upload(&FrameData::Nv12 {
                        y,
                        uv,
                        width: *width,
                        height: *height,
                        y_stride: *y_stride,
                        uv_stride: *uv_stride,
                    }),
                    Frame::Gpu { texture, slice, x, y, width, height, tex_width, tex_height, array_slice } => renderer.upload(&FrameData::Gpu {
                        texture,
                        slice: *slice,
                        x: *x,
                        y: *y,
                        width: *width,
                        height: *height,
                        tex_width: *tex_width,
                        tex_height: *tex_height,
                        array_slice: *array_slice,
                    }),
                };
                if let Err(e) = result {
                    eprintln!("upload: {e}");
                    self.last_error = Some(format!("upload: {e}"));
                    self.refresh_status();
                } else {
                    if self.last_error.as_deref().is_some_and(|e| e.starts_with("upload:")) {
                        upload_recovered = true;
                    }
                    uploaded = true;
                }
            }
        }
        if upload_recovered {
            self.last_error = None;
            self.refresh_status();
        }
        if uploaded || self.dirty {
            if let Some(renderer) = self.renderer.as_mut() {
                match renderer.draw() {
                    Ok(()) => {
                        // A transient present error is over once a frame lands.
                        if self.last_error.as_deref().is_some_and(|e| e.starts_with("present:")) {
                            self.last_error = None;
                            self.refresh_status();
                        }
                    }
                    Err(e) => {
                        self.last_error = Some(format!("present: {e}"));
                        self.refresh_status();
                    }
                }
            }
            self.dirty = false;
        }
    }

    /// True while a game covers the screen. Re-checked a second at a time: every
    /// presentation there costs GPU time and shows up in the driver's overlay.
    fn suspended(&mut self) -> bool {
        let now = Instant::now();
        if now >= self.fullscreen_check {
            self.fullscreen_check = now + Duration::from_secs(1);
            let fullscreen = desktop::fullscreen_app_in_front();
            if fullscreen != self.fullscreen {
                self.fullscreen = fullscreen;
                self.dirty = true;
            }
        }
        self.fullscreen
    }

    fn handle(&mut self, cmd: EngineCommand) -> bool {
        match cmd {
            EngineCommand::SetWallpaper(p) => self.set_wallpaper(p),
            EngineCommand::SetPaused(p) => {
                self.paused = p;
                self.dirty = true;
                self.refresh_status();
            }
            EngineCommand::SetFit(f) => {
                self.fit = f;
                if let Some(r) = &mut self.renderer {
                    r.set_fit(f);
                }
                self.dirty = true;
            }
            EngineCommand::Shutdown => return false,
        }
        true
    }
}

/// Starts the wallpaper engine thread.
pub fn start(settings: &Settings) -> EngineHandle {
    let (tx, rx) = std::sync::mpsc::channel::<EngineCommand>();
    let status = Arc::new(Mutex::new(EngineStatus::Stopped));
    let status_clone = status.clone();
    let initial = settings.clone();
    let join = std::thread::Builder::new()
        .name("wallpaper-engine".into())
        .spawn(move || engine_main(rx, initial, status_clone))
        .expect("spawn engine thread");
    EngineHandle { tx, status, join: Mutex::new(Some(join)) }
}

fn engine_main(rx: Receiver<EngineCommand>, settings: Settings, status: Arc<Mutex<EngineStatus>>) {
    let mut engine = Engine::new(status, &settings);
    engine.active_path = settings.active.clone();

    loop {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let mut alive = true;
        loop {
            match rx.try_recv() {
                Ok(cmd) => {
                    if cmd_is_shutdown(&cmd) {
                        alive = false;
                        break;
                    }
                    engine.handle(cmd);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    alive = false;
                    break;
                }
            }
        }
        if !alive {
            break;
        }
        engine.tick();

        // Wake up when the next frame is due instead of polling every few ms. The
        // cap keeps pause/fit/wallpaper commands responsive without costing frames.
        let sleep_for = match engine.source.as_ref() {
            Some(src) if !engine.paused && !engine.fullscreen => match src.next_due() {
                Some(due) => due.saturating_duration_since(Instant::now()),
                None => Duration::from_millis(50),
            },
            _ => Duration::from_millis(50),
        };
        std::thread::sleep(sleep_for.min(Duration::from_millis(50)));
    }

    // Shutdown: destroy our window cleanly.
    if let Some(h) = engine.hwnd {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

fn cmd_is_shutdown(cmd: &EngineCommand) -> bool {
    matches!(cmd, EngineCommand::Shutdown)
}
