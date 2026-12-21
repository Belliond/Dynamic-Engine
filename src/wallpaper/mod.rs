//! Wallpaper engine thread: owns the desktop-hosted window, the wgpu renderer and the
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

fn create_window() -> Result<HWND> {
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
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| anyhow!("CreateWindowExW failed: {e}"))?;
        Ok(hwnd)
    }
}

pub fn current_ram_mb() -> f64 {
    unsafe {
        let mut counters = windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS::default();
        let ok = windows::Win32::System::ProcessStatus::K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            std::mem::size_of::<windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS>() as u32,
        );
        if ok.as_bool() {
            counters.WorkingSetSize as f64 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

struct Engine {
    status: Arc<Mutex<EngineStatus>>,
    hwnd: Option<HWND>,
    attached: Option<desktop::Attached>,
    renderer: Option<Renderer>,
    source: Option<Source>,
    active_path: Option<String>,
    fit: Fit,
    paused: bool,
    dirty: bool,
    last_heartbeat: Instant,
    last_error: Option<String>,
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
        let alive = self.hwnd.is_some_and(|h| unsafe { IsWindow(Some(h)).as_bool() });
        if alive {
            return;
        }
        // (Re)create window, renderer and attach to the shell.
        self.renderer = None;
        self.attached = None;
        let hwnd = match create_window() {
            Ok(h) => h,
            Err(e) => {
                self.last_error = Some(format!("window: {e}"));
                self.refresh_status();
                return;
            }
        };
        self.hwnd = Some(hwnd);
        match desktop::attach(hwnd) {
            Ok(a) => self.attached = Some(a),
            Err(e) => {
                self.last_error = Some(format!("desktop attach: {e}"));
                self.refresh_status();
                return;
            }
        }
        let (_, _, vw, vh) = desktop::virtual_screen();
        match Renderer::new(hwnd, vw as u32, vh as u32) {
            Ok(mut r) => {
                r.set_fit(self.fit);
                self.renderer = Some(r);
            }
            Err(e) => {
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
        if let Some(a) = self.attached {
            if !desktop::host_alive(a.host) {
                // Explorer restarted: our child window is gone or orphaned.
                if let Some(h) = self.hwnd {
                    if unsafe { IsWindow(Some(h)).as_bool() } {
                        match desktop::attach(h) {
                            Ok(new_a) => self.attached = Some(new_a),
                            Err(_) => self.attached = None,
                        }
                    }
                }
            }
        }
        // Screen size change (resolution / monitor plugged in)
        if let Some(r) = &mut self.renderer {
            let (_, _, vw, vh) = desktop::virtual_screen();
            if (vw as u32, vh as u32) != r.screen_size() {
                r.resize(vw as u32, vh as u32);
                if let Some(h) = self.hwnd {
                    let _ = desktop::attach(h);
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
        match Source::open(&path) {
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
        if self.paused {
            return;
        }
        let mut uploaded = false;
        if let (Some(renderer), Some(src)) = (self.renderer.as_mut(), self.source.as_mut()) {
            while let Some(frame) = src.update() {
                match &frame {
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
                }
                uploaded = true;
            }
        }
        if uploaded || self.dirty {
            if let Some(renderer) = self.renderer.as_mut() {
                if let Err(e) = renderer.draw() {
                    self.last_error = Some(format!("present: {e}"));
                    self.refresh_status();
                }
            }
            self.dirty = false;
        }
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

        // Sleep less when animating, more when idle/paused to keep wakeups low.
        let animating = !engine.paused && engine.source.as_ref().is_some_and(|s| !s.is_static());
        let sleep_ms = if animating { 4 } else { 16 };
        std::thread::sleep(Duration::from_millis(sleep_ms));
    }

    // Shutdown: detach and destroy our window cleanly.
    if let Some(h) = engine.hwnd {
        desktop::detach(h);
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

fn cmd_is_shutdown(cmd: &EngineCommand) -> bool {
    matches!(cmd, EngineCommand::Shutdown)
}
