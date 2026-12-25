//! Wallpaper engine thread: owns the desktop-hosted window, the D3D11 renderer and the
//! active media source. Communicates with the UI through a command channel + shared status.

pub mod desktop;
pub mod gif;
pub mod image;
pub mod renderer;
pub mod scenes;
pub mod source;
pub mod video;

use crate::config::{Fit, Scene, Settings, FRAME_LIMITS};
use anyhow::{anyhow, Result};
use renderer::{FrameData, Renderer};
use scenes::{advance_scene_time, frame_interval, scene_uses_media, SceneConstants};
use source::{Frame, Source};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PerfInfo {
    pub fps: f32,
    pub frame_ms: f32,
    pub procedural: bool,
    pub paused: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EngineStatus {
    Stopped,
    Playing(String),
    Scene(Scene),
    Paused(String),
    Error(String),
}

#[derive(Debug, Clone)]
pub enum EngineCommand {
    SetWallpaper(Option<String>),
    SetPaused(bool),
    SetFit(Fit),
    SetModuleWallpaper(bool),
    SetSceneConfig { scene: Scene, speed: f32, blur: i32, fps: i32 },
    SetPauseOnFullscreen(bool),
    Shutdown,
}

pub struct EngineHandle {
    pub tx: Sender<EngineCommand>,
    pub status: Arc<Mutex<EngineStatus>>,
    pub perf: Arc<Mutex<PerfInfo>>,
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
    perf: Arc<Mutex<PerfInfo>>,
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
    scene: Scene,
    module_wallpaper: bool,
    scene_speed: f32,
    scene_blur: i32,
    frame_limit: i32,
    scene_time: f64,
    last_scene_tick: Option<Instant>,
    next_scene_due: Option<Instant>,
    fps_count: u32,
    fps_window: Instant,
    frame_ms_ema: f32,
    /// Last completed 1 s FPS measurement (0.0 until the first window closes).
    fps: f32,
    pause_on_fullscreen: bool,
    window_shown: bool,
}

impl Engine {
    fn new(status: Arc<Mutex<EngineStatus>>, perf: Arc<Mutex<PerfInfo>>, settings: &Settings) -> Self {
        Self {
            status,
            perf,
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
            scene: settings.scene,
            module_wallpaper: settings.module_wallpaper,
            scene_speed: settings.scene_speed,
            scene_blur: settings.scene_blur,
            frame_limit: settings.frame_limit,
            scene_time: 0.0,
            last_scene_tick: None,
            next_scene_due: None,
            fps_count: 0,
            fps_window: Instant::now(),
            frame_ms_ema: 0.0,
            fps: 0.0,
            pause_on_fullscreen: settings.pause_on_fullscreen,
            window_shown: false,
        }
    }

    fn set_status(&self, s: EngineStatus) {
        if let Ok(mut guard) = self.status.lock() {
            *guard = s;
        }
    }

    fn set_perf(&self, info: PerfInfo) {
        if let Ok(mut guard) = self.perf.lock() {
            *guard = info;
        }
    }

    fn refresh_status(&self) {
        // Module off wins over stale playback errors: the engine is intentionally idle.
        if !self.module_wallpaper {
            self.set_status(EngineStatus::Stopped);
            return;
        }
        if let Some(err) = &self.last_error {
            self.set_status(EngineStatus::Error(err.clone()));
            return;
        }
        if scene_uses_media(self.scene) {
            match &self.active_path {
                None => self.set_status(EngineStatus::Stopped),
                Some(p) if self.paused => self.set_status(EngineStatus::Paused(p.clone())),
                Some(p) => self.set_status(EngineStatus::Playing(p.clone())),
            }
        } else if self.paused {
            self.set_status(EngineStatus::Paused("Procedural scene".into()));
        } else {
            self.set_status(EngineStatus::Scene(self.scene));
        }
    }

    /// True when the desktop window should be visible and presenting.
    fn presentable(&self) -> bool {
        self.module_wallpaper
            && !self.paused
            && !self.fullscreen
            && (!scene_uses_media(self.scene) || self.active_path.is_some())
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
        // desktop::place() shows the window; remember that so the first non-presentable
        // tick can hide it.
        self.window_shown = true;
        let (_, _, vw, vh) = desktop::virtual_screen();
        let built = Renderer::new(hwnd, vw as u32, vh as u32).and_then(|mut r| {
            r.set_fit(self.fit);
            r.set_scene(self.scene)?;
            Ok(r)
        });
        match built {
            Ok(r) => self.renderer = Some(r),
            Err(e) => {
                let _ = unsafe { DestroyWindow(hwnd) };
                self.hwnd = None;
                self.attached = None;
                self.window_shown = false;
                self.last_error = Some(format!("renderer: {e}"));
                self.refresh_status();
                return;
            }
        }
        // Reload the source so its first frame is uploaded into the fresh renderer;
        // procedural scenes never open the decoder.
        let path = self.active_path.clone();
        self.source = None;
        self.last_error = None;
        if scene_uses_media(self.scene) {
            if let Some(p) = path {
                self.load_source(p);
            } else {
                self.dirty = true;
            }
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
                self.window_shown = false;
            }
        }
        if let Some(a) = self.attached {
            if !desktop::host_alive(a.hwnd) {
                // Explorer restarted: our child died with its parent, so drop the handle
                // and let ensure_window() rebuild it.
                self.hwnd = None;
                self.attached = None;
                self.window_shown = false;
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
        if !scene_uses_media(self.scene) {
            // Procedural scene active: remember the file for when My Desktop is
            // selected, but keep the decoder idle.
            self.refresh_status();
            return;
        }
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
        // Updates self.fullscreen when Pause on Fullscreen is on; returns
        // immediately without probing when it is off.
        let _ = self.suspended();
        if !self.presentable() {
            if self.window_shown {
                if let Some(h) = self.hwnd {
                    let _ = unsafe { ShowWindow(h, SW_HIDE) };
                }
                self.window_shown = false;
            }
            self.set_perf(PerfInfo {
                fps: 0.0,
                frame_ms: 0.0,
                procedural: false,
                paused: self.paused || !self.module_wallpaper || self.fullscreen,
            });
            self.last_scene_tick = None;
            self.next_scene_due = None;
            self.fps_count = 0;
            self.fps_window = Instant::now();
            self.fps = 0.0;
            return;
        }
        if !self.window_shown {
            if let Some(h) = self.hwnd {
                let _ = unsafe { ShowWindow(h, SW_SHOWNA) };
                self.window_shown = true;
            }
        }
        if !scene_uses_media(self.scene) {
            self.tick_procedural();
            return;
        }
        self.tick_media();
    }

    fn tick_procedural(&mut self) {
        let now = Instant::now();
        let dt = self.last_scene_tick.map(|t| now.saturating_duration_since(t)).unwrap_or_default();
        advance_scene_time(&mut self.scene_time, dt, self.scene_speed);
        self.last_scene_tick = Some(now);
        if self.next_scene_due.is_none_or(|d| now >= d) {
            let t0 = Instant::now();
            let result = match self.renderer.as_mut() {
                Some(r) if r.is_procedural() => {
                    let (w, h) = r.screen_size();
                    let h = h.max(1) as f32;
                    let c = SceneConstants {
                        time: self.scene_time as f32,
                        blur: self.scene_blur as f32,
                        ref_w: 540.0 * (w.max(1) as f32) / h,
                        ref_h: 540.0,
                        ..Default::default()
                    };
                    r.draw_scene(c)
                }
                // No compiled pipeline (renderer not built or shader compile failed):
                // never report frames that were not drawn.
                _ => {
                    self.set_perf(PerfInfo {
                        fps: 0.0,
                        frame_ms: 0.0,
                        procedural: false,
                        paused: false,
                    });
                    return;
                }
            };
            let draw_ms = t0.elapsed().as_secs_f32() * 1000.0;
            self.next_scene_due = Some(now + frame_interval(self.frame_limit));
            match result {
                Ok(()) => {
                    self.dirty = false;
                    if self.last_error.as_deref().is_some_and(|e| e.starts_with("present:")) {
                        self.last_error = None;
                        self.refresh_status();
                    }
                    // The first sample seeds the EMA instead of being scaled by
                    // 10 %, so the perf pill never reports a fraction of a real frame.
                    self.frame_ms_ema = if self.frame_ms_ema == 0.0 {
                        draw_ms
                    } else {
                        0.9 * self.frame_ms_ema + 0.1 * draw_ms
                    };
                    // Frames per second over a 1 s window: a real count of
                    // presented frames divided by elapsed wall time.
                    record_frame(&mut self.fps_count, &mut self.fps_window, &mut self.fps, now);
                    self.set_perf(PerfInfo {
                        fps: self.fps,
                        frame_ms: self.frame_ms_ema,
                        procedural: true,
                        paused: false,
                    });
                }
                Err(e) => {
                    // A failed Present is not a presented frame: report no
                    // procedural perf rather than a made-up rate.
                    self.last_error = Some(format!("present: {e}"));
                    self.refresh_status();
                    self.fps_count = 0;
                    self.fps_window = now;
                    self.fps = 0.0;
                    self.set_perf(PerfInfo {
                        fps: 0.0,
                        frame_ms: 0.0,
                        procedural: false,
                        paused: false,
                    });
                }
            }
        }
    }

    fn tick_media(&mut self) {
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
        self.set_perf(PerfInfo {
            fps: 0.0,
            frame_ms: 0.0,
            procedural: false,
            paused: false,
        });
    }

    /// True while a game covers the screen. Re-checked a second at a time: every
    /// presentation there costs GPU time and shows up in the driver's overlay.
    fn suspended(&mut self) -> bool {
        if !self.pause_on_fullscreen {
            return false;
        }
        let now = Instant::now();
        if should_probe_fullscreen(true, now, self.fullscreen_check) {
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
            EngineCommand::SetModuleWallpaper(on) => {
                self.module_wallpaper = on;
                self.dirty = true;
                self.refresh_status();
            }
            EngineCommand::SetSceneConfig { scene, speed, blur, fps } => {
                self.scene_speed = speed.clamp(0.2, 2.5);
                self.scene_blur = blur.clamp(0, 16);
                self.frame_limit = if FRAME_LIMITS.contains(&fps) { fps } else { FRAME_LIMITS[1] };
                if scene != self.scene {
                    self.scene = scene;
                    self.scene_time = 0.0;
                    self.last_scene_tick = None;
                    self.next_scene_due = None;
                    self.fps_count = 0;
                    self.fps = 0.0;
                    self.frame_ms_ema = 0.0;
                    self.fps_window = Instant::now();
                    self.last_error = None;
                    if let Some(r) = &mut self.renderer {
                        if let Err(e) = r.set_scene(scene) {
                            eprintln!("scene: {e}");
                            self.last_error = Some(format!("scene: {e}"));
                        }
                    }
                    if scene_uses_media(scene) {
                        // My Desktop resumes the library source.
                        let path = self.active_path.clone();
                        if let Some(p) = path {
                            self.load_source(p);
                        } else {
                            self.source = None;
                            if let Some(r) = &mut self.renderer {
                                r.clear();
                            }
                            self.dirty = true;
                        }
                    } else {
                        // Procedural: unload the decoder.
                        self.source = None;
                    }
                } else if !scene_uses_media(scene) {
                    // Same scene: retry a failed compile, otherwise this is a no-op.
                    if let Some(r) = &mut self.renderer {
                        match r.set_scene(scene) {
                            Ok(()) => {
                                if self.last_error.as_deref().is_some_and(|e| e.starts_with("scene:")) {
                                    self.last_error = None;
                                }
                            }
                            Err(e) => {
                                eprintln!("scene: {e}");
                                self.last_error = Some(format!("scene: {e}"));
                            }
                        }
                    }
                }
                self.dirty = true;
                self.refresh_status();
            }
            EngineCommand::SetPauseOnFullscreen(on) => {
                self.pause_on_fullscreen = on;
                if on {
                    // Probe on the next tick instead of waiting for the old 1 s slot.
                    self.fullscreen_check = Instant::now();
                } else {
                    self.fullscreen = false;
                    self.fullscreen_check = Instant::now() + Duration::from_secs(1);
                    self.dirty = true;
                }
            }
            EngineCommand::Shutdown => return false,
        }
        true
    }
}

/// Whether the 1 s fullscreen probe should run on this tick. When Pause on
/// Fullscreen is off, the probe (and `fullscreen_app_in_front()`) is never called.
fn should_probe_fullscreen(pause_on_fullscreen: bool, now: Instant, next_check: Instant) -> bool {
    pause_on_fullscreen && now >= next_check
}

/// Records one presented procedural frame in the 1 s FPS window.
///
/// The window opens on the first frame and closes on the first frame at least
/// one second later; the rate is the number of frame intervals divided by the
/// real elapsed time, so a partial window or an idle gap can never inflate it.
fn record_frame(count: &mut u32, window: &mut Instant, fps: &mut f32, now: Instant) {
    if *count == 0 {
        *window = now;
        *count = 1;
        return;
    }
    *count += 1;
    let elapsed = now.saturating_duration_since(*window);
    if elapsed >= Duration::from_secs(1) {
        *fps = (*count - 1) as f32 / elapsed.as_secs_f32();
        *count = 0;
        *window = now;
    }
}

/// Starts the wallpaper engine thread.
pub fn start(settings: &Settings) -> EngineHandle {
    let (tx, rx) = std::sync::mpsc::channel::<EngineCommand>();
    let status = Arc::new(Mutex::new(EngineStatus::Stopped));
    let perf = Arc::new(Mutex::new(PerfInfo::default()));
    let status_clone = status.clone();
    let perf_clone = perf.clone();
    let initial = settings.clone();
    let join = std::thread::Builder::new()
        .name("wallpaper-engine".into())
        .spawn(move || engine_main(rx, initial, status_clone, perf_clone))
        .expect("spawn engine thread");
    EngineHandle { tx, status, perf, join: Mutex::new(Some(join)) }
}

fn engine_main(
    rx: Receiver<EngineCommand>,
    settings: Settings,
    status: Arc<Mutex<EngineStatus>>,
    perf: Arc<Mutex<PerfInfo>>,
) {
    let mut engine = Engine::new(status, perf, &settings);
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
        let now = Instant::now();
        let sleep_for = if engine.presentable() && !scene_uses_media(engine.scene) {
            match engine.next_scene_due {
                Some(due) => due.saturating_duration_since(now),
                None => Duration::from_millis(50),
            }
        } else if engine.presentable() {
            match engine.source.as_ref().and_then(|src| src.next_due()) {
                Some(due) => due.saturating_duration_since(now),
                None => Duration::from_millis(50),
            }
        } else {
            Duration::from_millis(50)
        };
        std::thread::sleep(sleep_for.min(Duration::from_millis(50)));
    }

    // Shutdown: destroy our window cleanly and report stopped.
    if let Some(h) = engine.hwnd {
        unsafe {
            let _ = DestroyWindow(h);
        }
        engine.hwnd = None;
        engine.window_shown = false;
    }
    engine.set_perf(PerfInfo::default());
    engine.set_status(EngineStatus::Stopped);
}

fn cmd_is_shutdown(cmd: &EngineCommand) -> bool {
    matches!(cmd, EngineCommand::Shutdown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Scene;

    fn test_engine(settings: &Settings) -> Engine {
        let status = Arc::new(Mutex::new(EngineStatus::Stopped));
        let perf = Arc::new(Mutex::new(PerfInfo::default()));
        Engine::new(status, perf, settings)
    }

    #[test]
    fn presentable_requires_module_on_unpaused_not_fullscreen_and_media_file() {
        let s = Settings::default();
        let mut e = test_engine(&s);
        // My Desktop without an active file must hide the desktop window, not paint black.
        assert!(!e.presentable());
        e.active_path = Some("C:\\wallpapers\\a.mp4".into());
        assert!(e.presentable());
        e.paused = true;
        assert!(!e.presentable());
        e.paused = false;
        e.module_wallpaper = false;
        assert!(!e.presentable());
        e.module_wallpaper = true;
        e.fullscreen = true;
        assert!(!e.presentable());
        e.fullscreen = false;
        // Procedural scenes need no media file.
        e.scene = Scene::Aurora;
        e.active_path = None;
        assert!(e.presentable());
        e.paused = true;
        assert!(!e.presentable());
        e.paused = false;
        e.module_wallpaper = false;
        assert!(!e.presentable());
        e.module_wallpaper = true;
        e.fullscreen = true;
        assert!(!e.presentable());
    }

    #[test]
    fn refresh_status_covers_procedural_paused_and_module_off() {
        let s = Settings::default();
        let mut e = test_engine(&s);
        e.refresh_status();
        assert_eq!(*e.status.lock().unwrap(), EngineStatus::Stopped);
        e.active_path = Some("C:\\wallpapers\\a.mp4".into());
        e.refresh_status();
        assert_eq!(
            *e.status.lock().unwrap(),
            EngineStatus::Playing("C:\\wallpapers\\a.mp4".into())
        );
        e.paused = true;
        e.refresh_status();
        assert_eq!(
            *e.status.lock().unwrap(),
            EngineStatus::Paused("C:\\wallpapers\\a.mp4".into())
        );
        e.paused = false;
        e.scene = Scene::Waves;
        e.refresh_status();
        assert_eq!(*e.status.lock().unwrap(), EngineStatus::Scene(Scene::Waves));
        e.paused = true;
        e.refresh_status();
        assert_eq!(
            *e.status.lock().unwrap(),
            EngineStatus::Paused("Procedural scene".into())
        );
        e.paused = false;
        e.module_wallpaper = false;
        e.refresh_status();
        assert_eq!(*e.status.lock().unwrap(), EngineStatus::Stopped);
        e.module_wallpaper = true;
        e.last_error = Some("boom".into());
        e.refresh_status();
        assert_eq!(
            *e.status.lock().unwrap(),
            EngineStatus::Error("boom".into())
        );
        // Module off reports Stopped even when a stale playback error exists.
        e.module_wallpaper = false;
        e.refresh_status();
        assert_eq!(*e.status.lock().unwrap(), EngineStatus::Stopped);
    }

    #[test]
    fn set_scene_config_clamps_and_resets_on_scene_change() {
        let s = Settings::default();
        let mut e = test_engine(&s);
        e.active_path = Some("C:\\wallpapers\\a.mp4".into());
        e.scene_time = 5.0;
        e.last_scene_tick = Some(Instant::now());
        e.next_scene_due = Some(Instant::now());
        e.handle(EngineCommand::SetSceneConfig {
            scene: Scene::Stars,
            speed: 9.0,
            blur: 99,
            fps: 75,
        });
        assert_eq!(e.scene, Scene::Stars);
        assert_eq!(e.scene_speed, 2.5);
        assert_eq!(e.scene_blur, 16);
        assert_eq!(e.frame_limit, 60);
        assert_eq!(e.scene_time, 0.0);
        assert!(e.last_scene_tick.is_none());
        assert!(e.next_scene_due.is_none());
        assert_eq!(*e.status.lock().unwrap(), EngineStatus::Scene(Scene::Stars));

        // Same scene: values still clamp, but the animation time is kept.
        e.scene_time = 2.0;
        e.handle(EngineCommand::SetSceneConfig {
            scene: Scene::Stars,
            speed: 0.1,
            blur: -5,
            fps: 120,
        });
        assert_eq!(e.scene_speed, 0.2);
        assert_eq!(e.scene_blur, 0);
        assert_eq!(e.frame_limit, 120);
        assert_eq!(e.scene_time, 2.0);
    }

    #[test]
    fn module_wallpaper_and_pause_on_fullscreen_commands() {
        let s = Settings::default();
        let mut e = test_engine(&s);
        e.handle(EngineCommand::SetModuleWallpaper(false));
        assert!(!e.module_wallpaper);
        assert!(!e.presentable());
        assert_eq!(*e.status.lock().unwrap(), EngineStatus::Stopped);
        e.handle(EngineCommand::SetModuleWallpaper(true));
        assert!(e.module_wallpaper);
        e.fullscreen = true;
        e.handle(EngineCommand::SetPauseOnFullscreen(false));
        assert!(!e.pause_on_fullscreen);
        assert!(!e.fullscreen);
        assert!(!e.suspended());
    }

    #[test]
    fn pause_on_fullscreen_off_never_probes() {
        let now = Instant::now();
        let past = now - Duration::from_secs(1);
        let future = now + Duration::from_secs(1);
        assert!(!should_probe_fullscreen(false, now, past));
        assert!(!should_probe_fullscreen(false, now, future));
        assert!(should_probe_fullscreen(true, now, past));
        assert!(!should_probe_fullscreen(true, now, future));
    }

    #[test]
    fn scene_switch_stops_media_and_keeps_active_path() {
        let s = Settings::default();
        let mut e = test_engine(&s);
        e.active_path = Some("C:\\wallpapers\\a.mp4".into());
        e.scene = Scene::Aurora;
        e.refresh_status();
        // Selecting a procedural scene keeps the path for My Desktop but does
        // not need a decoder or present media.
        e.set_wallpaper(Some("C:\\wallpapers\\b.mp4".into()));
        assert_eq!(e.active_path.as_deref(), Some("C:\\wallpapers\\b.mp4"));
        assert!(e.presentable());
        assert_eq!(*e.status.lock().unwrap(), EngineStatus::Scene(Scene::Aurora));

        // Back to My Desktop with that file: media presents and reports Playing.
        e.scene = Scene::Mydesktop;
        e.refresh_status();
        assert!(e.presentable());
        assert_eq!(
            *e.status.lock().unwrap(),
            EngineStatus::Playing("C:\\wallpapers\\b.mp4".into())
        );

        // My Desktop with no active file: no black desktop, not presentable.
        e.set_wallpaper(None);
        assert!(!e.presentable());
        assert_eq!(*e.status.lock().unwrap(), EngineStatus::Stopped);
    }

    #[test]
    fn engine_handle_shares_perf_with_engine() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let handle = EngineHandle {
            tx,
            status: Arc::new(Mutex::new(EngineStatus::Stopped)),
            perf: Arc::new(Mutex::new(PerfInfo::default())),
            join: Mutex::new(None),
        };
        let e = Engine::new(handle.status.clone(), handle.perf.clone(), &Settings::default());
        let info = PerfInfo { fps: 59.5, frame_ms: 1.25, procedural: true, paused: false };
        e.set_perf(info);
        assert_eq!(*handle.perf.lock().unwrap(), info);
    }

    #[test]
    fn fps_window_counts_real_presented_frames() {
        let mut count = 0u32;
        let mut window = Instant::now();
        let mut fps = 0.0f32;
        let t0 = window;

        // The first frame only opens the window: no rate can be measured yet.
        record_frame(&mut count, &mut window, &mut fps, t0);
        assert_eq!(count, 1);
        assert_eq!(fps, 0.0);

        // 60 intervals at 60 Hz: the reported rate is intervals / elapsed time.
        for i in 1..=60u64 {
            let now = t0 + Duration::from_micros(16_667 * i);
            record_frame(&mut count, &mut window, &mut fps, now);
        }
        assert!((fps - 60.0).abs() < 0.05, "fps {fps}");
        assert_eq!(count, 0, "a closed window restarts on the next frame");

        // A slow 30 Hz window is reported as 30, not as a partial-window spike.
        let t1 = t0 + Duration::from_secs(5);
        for i in 0..=31u64 {
            let now = t1 + Duration::from_micros(33_333 * i);
            record_frame(&mut count, &mut window, &mut fps, now);
        }
        assert!((fps - 30.0).abs() < 0.05, "fps {fps}");
    }
}
