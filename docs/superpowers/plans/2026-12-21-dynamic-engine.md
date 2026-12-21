# Dynamic Engine Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement task-by-task. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Free, low-RAM Windows live-wallpaper engine in Rust (video/GIF/image behind desktop icons) with a Dynamic Island file shelf.

**Architecture:** One process, three threads: Slint UI (library + island), Win32+wgpu+Media Foundation wallpaper engine, Win32 tray. Shared settings + command channel.

**Tech Stack:** Rust, `windows` 0.62 (Win32, COM, Media Foundation), `wgpu` 30, `slint` 1.19, `gif`, `image`, `serde`/`serde_json`.

**Spec:** `docs/superpowers/specs/2026-12-21-dynamic-engine-design.md`

## Global Constraints

- Windows only; `x86_64-pc-windows-gnu`; `C:\mingw64\bin` must be on PATH.
- MIT license; no ffmpeg, no WebView2, no Electron.
- Settings live in `%APPDATA%\DynamicEngine\settings.json`.
- Never modify `SHELLDLL_DefView` or Explorer's windows; only reparent our own window.
- Shelf never moves/copies user files implicitly.

## Review Focus

- Explorer restart while running → wallpaper window must re-attach, not vanish.
- Missing/corrupt media file → app must not crash; falls back to static/default and shows status.
- Monitor resolution change / DPI change → wallpaper window resizes to virtual screen.
- Dropping the same file twice → deduplicated, not duplicated in shelf.
- Unsupported video codec → clear error status, no hang.

---

### Task 1: Scaffold + config + single instance

**Files:** `Cargo.toml`, `build.rs`, `.gitignore`, `src/main.rs`, `src/config.rs`, `LICENSE`, `README.md`

- [ ] Cargo project `dynamic-engine`, deps pinned to cached versions; `build.rs` runs `slint_build::compile("ui/library.slint")` and `ui/island.slint`.
- [ ] `config.rs`: `Settings` struct (serde), `load()`/`save()` to `%APPDATA%\DynamicEngine\settings.json`, defaults. Unit test: roundtrip save/load in temp dir, defaults on missing file.
- [ ] Single instance: named mutex `Global\DynamicEngine`; second launch sends `WM_SHOWLIBRARY` to existing window and exits.
- [ ] `cargo test`, commit, push.

### Task 2: Desktop attach (`wallpaper/desktop.rs`)

**Files:** `src/wallpaper/desktop.rs`, `src/wallpaper/mod.rs`

- [ ] `attach(hwnd) -> Result<HostKind>`: send `0x052C` (`wParam=0xD, lParam=1`, then `0,0`) to `Progman`; find `SHELLDLL_DefView`; modern layout (DefView parent == Progman): child `WorkerW` of Progman, else Progman behind DefView; classic layout: top-level `WorkerW` after DefView's host.
- [ ] Own window created as `WS_POPUP`, flipped to `WS_CHILD`, `WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`, parented, sized to virtual screen `SM_XVIRTUALSCREEN..`.
- [ ] `is_alive()` check + re-attach on `TaskbarCreated`/timer; `detach()` on exit (SetParent(None) before destroy).
- [ ] Verify on host: HWND parent is WorkerW/Progman and a solid-color/rendered window is visible behind icons.

### Task 3: wgpu renderer (`wallpaper/renderer.rs`)

**Files:** `src/wallpaper/renderer.rs`

- [ ] `Renderer::new(hwnd, w, h)` — wgpu instance (DX12, fallback GL), surface from raw HWND, fullscreen triangle.
- [ ] Pipelines: RGBA (image/GIF) and NV12 (video, Y `R8` + UV `Rg8` textures, WGSL converts to RGB).
- [ ] Uniform `fit` matrix: fill (cover crop), fit (contain letterbox), stretch, center; `resize()` recreates surface config + textures.
- [ ] Unit test for fit-matrix math (portrait video into landscape screen, all 4 modes).

### Task 4: Media sources (`wallpaper/source.rs`, `video.rs`, `gif.rs`, `image.rs`)

**Files:** `src/wallpaper/source.rs`, `video.rs`, `gif.rs`, `image.rs`

- [ ] `Source` enum + `next_frame(&mut self, elapsed) -> Option<Frame>` where `Frame` is `Nv12{data, w, h}` or `Rgba{data, w, h}`.
- [ ] Image: `image::open` → RGBA, static.
- [ ] GIF: streaming `gif` decoder, per-frame delay, loop by re-creating decoder from retained bytes.
- [ ] Video: MF startup, `MFCreateSourceReaderFromURL` with `MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS`, NV12 output (fallback RGB32 → RGBA), pacing by sample timestamps, seek to 0 on `ENDOFSTREAM`. Single frame buffer alive.
- [ ] Errors returned as `Result`, never panic; unknown extension → error.

### Task 5: Engine thread + commands (`wallpaper/mod.rs`)

**Files:** `src/wallpaper/mod.rs`, `src/main.rs`

- [ ] Engine thread: create window + message loop (PeekMessage pump), attach, create renderer, load active source, render loop (~vsync/60fps timer), handle `SetWallpaper(path)`, `SetPaused(bool)`, `SetFit(Fit)`, `Resize`.
- [ ] Pause: skip presenting (and optionally stop decoding); resume.
- [ ] Status channel to UI (`Playing/Paused/Error(msg)`), current RAM usage via `GetProcessMemoryInfo`.

### Task 6: Library window + tray (`ui/library.slint`, `src/ui.rs`, `src/tray.rs`)

**Files:** `ui/library.slint`, `src/ui.rs`, `src/tray.rs`

- [ ] Slint library: active wallpaper header, status + RAM, Add wallpaper (Win32 `GetOpenFileNameW`), list with select/remove, fit mode selector, pause toggle, island toggle, autostart checkbox (HKCU Run).
- [ ] Tray: `Shell_NotifyIconW` icon (generated programmatically), left-click opens library, right-click menu (Open Library, Pause/Resume, Show/Hide Island, Quit).
- [ ] Closing library hides to tray; Quit exits cleanly (detach wallpaper, remove tray icon).

### Task 7: Dynamic Island (`ui/island.slint`, `src/island.rs`)

**Files:** `ui/island.slint`, `src/island.rs`

- [ ] Slint transparent `no-frame`, `always-on-top` window, top-center of primary monitor; compact pill ↔ expanded shelf on hover / drag-over; shows count + file names + icons.
- [ ] Native OLE drop target (`RegisterDragDrop` + `IDropTarget` impl via `windows` crate `implement`): `CF_HDROP` → add paths (dedupe).
- [ ] Drag-out: `DoDragDrop` with `SHCreateDataObject`/`IDataObject` + `IDropSource` impl on press+move over item.
- [ ] Click item → `SHOpenFolderAndSelectItems`; remove button; Clear all; auto-clear timer (settings `island_autoclear_secs`).
- [ ] Verify: drop files from Explorer onto island, drag out to Explorer/another app, dedupe, clear.

### Task 8: Polish + release

- [ ] README (features, build, usage, RAM comparison, codec notes, roadmap), LICENSE MIT, app icon, `cargo build --release`, run from `target/release`, measure RAM, commit, push, create GitHub release v0.1.0.
