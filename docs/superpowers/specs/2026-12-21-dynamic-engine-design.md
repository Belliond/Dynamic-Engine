# Dynamic Engine — Design

Date: 2026-12-21
Status: approved-by-owner (owner asked to proceed without a question round)

## Intent

A free, open-source, low-RAM alternative to Wallpaper Engine for Windows, written in Rust.
The owner does not own Wallpaper Engine and does not want to depend on it: Dynamic Engine
plays its own wallpapers (video, GIF, static image) behind the desktop icons, and ships a
"Dynamic Island" overlay that acts as a temporary shelf for files during drag and drop.

## Goals

- Video (`.mp4` / H.264 etc. decoded by Media Foundation), animated GIF, and static image
  wallpapers rendered behind desktop icons on Windows 10/11 (incl. 24H2+ / 25H2+ shell).
- Low RAM: hardware video decode through Media Foundation, single wgpu surface, no WebView,
  no Electron, no per-frame full-screen RGBA buffers kept in memory.
- Dynamic Island: always-on-top transparent pill at the top of the primary screen. Files
  dropped on it are held temporarily (references only, never copied/moved implicitly),
  can be dragged out into any OLE drop target (Explorer, browser upload, chat app…), opened
  in Explorer, or cleared. Idle pill stays tiny; expands on hover / drag-over.
- Tray icon + library window to add wallpapers, pick the active one, choose fit mode
  (fill / fit / stretch / center), pause, toggle the island, quit.
- Settings persisted in `%APPDATA%\DynamicEngine\settings.json`.
- Everything committed and pushed to GitHub (`Dynamic Engine`).

## Non-goals (v1)

- Wallpaper Engine proprietary format (`.pkg`, `scene.json`, `.tex`) — the owner has no
  Wallpaper Engine assets; the format is undocumented and not needed for the goal.
- Web/HTML wallpapers, audio playback, multi-monitor per-screen wallpapers, Steam Workshop.
- Auto-update, installers, code signing.

## Constraints

- Windows only, Rust (stable, `x86_64-pc-windows-gnu` toolchain on the owner's machine).
- Free for anyone to use (MIT license).
- Crate set: `windows` (Win32/COM), `wgpu` (render), `slint` (UI), `gif`, `image`, `serde`,
  `serde_json`, `windows` Media Foundation. No ffmpeg binary, no WebView2.

## Approaches considered

| # | Approach | Verdict |
|---|----------|---------|
| A | Native Win32 wallpaper window (WorkerW/Progman) + wgpu + Media Foundation hw decode + Slint UI | **Chosen** — lowest RAM, hardware decode, no external runtime |
| B | FFmpeg (`ffmpeg-next` or sidecar) + wgpu | Works for every codec (webm/vp9) but ships/needs ffmpeg DLLs and uses more CPU/RAM; revisit if webm support is requested |
| C | WebView2 / Tauri playing HTML5 `<video>` | Fastest to build, but 150–300 MB per display — contradicts the low-RAM goal; rejected |

## Architecture

Single process, three threads:

1. **Main thread — UI (Slint)**: library window (hidden until opened from tray) and the
   Dynamic Island window. Uses Slint `backend-winit` + `femtovg`; island window is
   `no-frame`, `always-on-top`, transparent background.
2. **Wallpaper engine thread**: owns a borderless `WS_CHILD` window parented into the
   desktop shell (Progman's child `WorkerW` on Win11 24H2+, top-level `WorkerW` sibling on
   older builds; fallback: Progman directly behind `SHELLDLL_DefView`). Runs the wgpu render
   loop and decodes frames on demand:
   - **Video** — Media Foundation `IMFSourceReader` with hardware transforms enabled,
     NV12 output → two wgpu textures (`R8` Y plane, `Rg8` UV plane) → fullscreen-triangle
     shader does NV12→RGB + fit transform. Only the current frame is alive at a time.
   - **GIF** — `gif` streaming decoder; frame decoded on demand, uploaded as RGBA, delay
     respected; file bytes kept, frames not cached.
   - **Image** — decoded once with `image`, uploaded once.
   - Re-attaches itself when Explorer restarts (`TaskbarCreated` / host HWND invalid).
3. **Tray thread** — Win32 `Shell_NotifyIconW` + popup menu: Open Library, Pause/Resume,
   Show/Hide Island, Quit. Sends commands to the engine over a channel / shared state.

State: `Arc<Mutex<Settings>>` + a command channel to the engine; engine publishes status
(`Playing`, `Paused`, `Stopped`) for the library window.

### Dynamic Island

- Slint window, top-center of primary monitor, `no-frame`, `always-on-top`, transparent
  rounded pill; idle = compact bar, hover/drag-over = expanded shelf list.
- Drop-in: native OLE `IDropTarget` registered with `RegisterDragDrop` on the island HWND
  (Slint's winit backend does not wire winit drop events), accepts `CF_HDROP`; paths are
  appended to the shelf (deduplicated).
- Drag-out: on press + move over a shelf item, `DoDragDrop` with an `IDataObject`
  providing `CF_HDROP` (via `SHCreateDataObject`) and an `IDropSource`; files are never
  copied — the target receives the original paths.
- Actions per item: drag out, click to reveal in Explorer, remove. `Clear all`. Shelf
  auto-clears after 15 minutes (configurable) to stay "temporary".
- Right-click on the island: Hide island / Open library / Quit.

### Config file

`%APPDATA%\DynamicEngine\settings.json`:

```json
{
  "library": ["C:\\path\\to\\clip.mp4"],
  "active": "C:\\path\\to\\clip.mp4",
  "fit": "fill",
  "paused": false,
  "island_enabled": true,
  "island_autoclear_secs": 900
}
```

## Milestones

1. Scaffold (git, docs, Cargo, config, single-instance) + wallpaper engine: attach, image,
   GIF, video, fit modes, loop. Verified on the owner's Win11 machine.
2. Library window + tray (add/select/remove, pause, fit, status, RAM shown).
3. Dynamic Island (drop-in, shelf, drag-out, reveal, clear, auto-clear).
4. README, license, release build, push to GitHub.

## Risks / open

- Win11 24H2+ shell topology differs from older builds → topology auto-detection with
  fallbacks (WorkerW child of Progman → Progman behind DefView → classic WorkerW sibling).
- `windows-gnu` toolchain needs `C:\mingw64\bin` on PATH for linking.
- Codec coverage limited to what Media Foundation has installed (H.264/HEVC/AV1 on Win11);
  WebM/VP9 may not play without the Store "Web Media Extensions" — documented in README.
- Drag-out OLE is the riskiest island piece; drop-in and reveal ship first.
