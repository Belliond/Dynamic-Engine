#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod clock;
mod config;
mod island;
mod nvidia;
mod preview;
mod taskbar;
mod telemetry;
mod tray;
mod ui;
mod wallpaper;
mod weather;
mod widgets;

slint::include_modules!();

use app::{AppCore, AppEvent};
use config::Settings;
use slint::{ComponentHandle, Timer, TimerMode};
use std::sync::mpsc;
use std::time::Duration;
use wallpaper::EngineCommand;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

fn main() {
    if nvidia::run_helper() {
        return;
    }
    if let Err(e) = run() {
        let text = format!("Dynamic Engine failed to start:\n{e:#}");
        let msg_w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            MessageBoxW(
                None,
                PCWSTR(msg_w.as_ptr()),
                w!("Dynamic Engine"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

fn run() -> anyhow::Result<()> {
    let minimized = std::env::args().any(|a| a == "--minimized");
    let _mutex = unsafe { CreateMutexW(None, false, w!("Global\\DynamicEngine")) };
    if let Ok(_handle) = &_mutex {
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            if !minimized {
                tray::show_existing();
            }
            return Ok(());
        }
    }

    let ole_ok = unsafe { OleInitialize(None).is_ok() };
    // Own the DPI mode before any window/metric call: the engine thread measures the
    // screen before Slint's event loop starts, and an unaware process gets 1536x864
    // instead of 1920x1080 on a 125% display.
    let _ = unsafe {
        windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        )
    };
    // Desktop clock/widgets are created as children of the desktop host from
    // creation (see desktop::with_slint_parent).
    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(wallpaper::desktop::winit_attributes)
        .select()?;
    let settings = Settings::load();
    // `taskbar` keeps the last non-off mode; `module_taskbar` decides whether it applies.
    taskbar::start(taskbar::Appearance::from_settings(&settings));
    let engine = wallpaper::start(&settings);
    let core = AppCore::new(settings, engine);
    taskbar::set_activity_core(core.clone());
    let (app_tx, app_rx) = mpsc::channel::<AppEvent>();

    let library = ui::create_library(core.clone())?;
    let island = island::Island::new(core.clone(), app_tx.clone())?;
    // After create_library: the fontique collection needs Slint's platform initialized.
    let clock = clock::Clock::new(core.clone())?;
    let widgets = widgets::Widgets::new(core.clone())?;
    let tray = tray::spawn(core.clone(), app_tx);
    if !minimized {
        ui::show_library(&library);
    }

    let timer = Timer::default();
    let preview_timer = Timer::default();
    let lib_weak = library.as_weak();
    let timer_core = core.clone();
    let preview_weak = lib_weak.clone();
    let preview_core = core.clone();
    let mut lib_focused = false;
    let mut preview_active = false;
    let mut preview_size = (0u32, 0u32);
    // 20 fps preview polling; matches the engine's capture cadence so each
    // poll gets a fresh frame without making the software renderer busy.
    const PREVIEW_POLL: Duration = Duration::from_millis(50);
    timer.start(
        TimerMode::Repeated,
        Duration::from_millis(100),
        move || {
            loop {
                match app_rx.try_recv() {
                    Ok(AppEvent::ShowLibrary) => {
                        if let Some(w) = lib_weak.upgrade() {
                            ui::show_library(&w);
                        }
                    }
                    Ok(AppEvent::Quit) => {
                        let _ = slint::quit_event_loop();
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) | Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
            if let Some(w) = lib_weak.upgrade() {
                // The HWND only exists after the event loop has spun once, so the
                // initial foreground request made before the loop is retried here.
                if !lib_focused && w.window().is_visible() && ui::hwnd_of(&w.window()).is_some() {
                    ui::center_library(&w);
                    ui::focus_library(&w);
                    lib_focused = true;
                }
                // Live preview only runs while the window is actually on screen
                // (visible, not minimized, not cloaked, not covered). Hidden or
                // minimized: the engine gets no preview work and the UI timer is
                // stopped, so idle cost stays at zero.
                let on_screen = ui::on_screen(&w);
                if on_screen != preview_active {
                    preview_active = on_screen;
                    if on_screen {
                        let size = ui::preview_pixel_size(w.window().scale_factor() as f64);
                        preview_size = size;
                        let _ = timer_core.engine.tx.send(EngineCommand::SetPreviewSize(size.0, size.1));
                        let _ = timer_core.engine.tx.send(EngineCommand::SetPreview(true));
                        let pw = preview_weak.clone();
                        let pc = preview_core.clone();
                        preview_timer.start(TimerMode::Repeated, PREVIEW_POLL, move || {
                            if let Some(w) = pw.upgrade() {
                                ui::refresh_preview(&w, &pc);
                            }
                        });
                    } else {
                        let _ = timer_core.engine.tx.send(EngineCommand::SetPreview(false));
                        preview_timer.stop();
                        preview_size = (0, 0);
                    }
                }
                // Hidden library: nothing to refresh; skip the settings clone, row
                // diffing and RAM query while the window is not on screen.
                if on_screen {
                    // Follow DPI changes (e.g. moved to another monitor) so the
                    // engine readback stays one-to-one with the stage pixels.
                    let size = ui::preview_pixel_size(w.window().scale_factor() as f64);
                    if size != preview_size {
                        preview_size = size;
                        let _ = timer_core.engine.tx.send(EngineCommand::SetPreviewSize(size.0, size.1));
                    }
                    ui::refresh_library(&w, &timer_core);
                }
            }
        },
    );

    slint::run_event_loop()?;

    drop(timer);
    let _ = core.engine.tx.send(EngineCommand::Shutdown);
    taskbar::shutdown();
    tray.stop();
    drop(island);
    drop(widgets);
    drop(clock);
    if let Some(join) = core.engine.join.lock().unwrap().take() {
        let _ = join.join();
    }
    drop(library);
    if ole_ok {
        unsafe {
            OleUninitialize();
        }
    }
    Ok(())
}
