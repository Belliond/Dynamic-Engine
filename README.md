# Dynamic Engine

A free, open-source, low-RAM live wallpaper engine for Windows, written in Rust.

- Video wallpapers (MP4/M4V/MOV/MKV/WMV/AVI) decoded with Windows Media Foundation,
  on the GPU when the graphics driver supports the codec (software fallback otherwise)
- Animated GIF and static image wallpapers (PNG/JPG/JPEG/WEBP/BMP)
- Renders behind the desktop icons through a D3D11 flip-model swapchain, with the GPU
  video processor doing the NV12 conversion and the scaling (no D3D12, no shaders)
- **Dynamic Island**: an always-on-top pill at the top of the screen that temporarily holds files you drop on it. It never copies or moves files; drag files back out, reveal them in Explorer, or let the shelf auto-clear.
- Fit modes: Fill, Fit, Stretch, Center
- Tray icon, optional start with Windows, single small process (no WebView2/Electron/FFmpeg)

## The NVIDIA overlay's FPS counter

A wallpaper behind the desktop icons has to present frames to be visible; GDI and
DirectComposition both draw nothing inside the desktop host window, so a DXGI
swapchain is the only path. NVIDIA's overlay counts every one of those presents and
reports the wallpaper's frame rate instead of `FPS N/A` on the desktop — the same
reason Wallpaper Engine users see the counter over their desktop.

The tray menu has **Hide my FPS from the NVIDIA overlay**: it sets the driver's
per-application flag `0x809D5F60` on a `Dynamic Engine` profile, which is the same
switch NVIDIA Profile Inspector exposes. Writing a driver profile needs administrator
rights, so that one click asks for it and nothing else in the app ever does.

## Requirements

- Windows 10/11 (64-bit), a DirectX 11 capable GPU

## Build

Requires a Rust toolchain and a C linker (MinGW or MSVC):

```powershell
cargo build --release
```

The executable is at `target\release\dynamic-engine.exe`.

## Usage

- Run `dynamic-engine.exe` to open the library window and add wallpapers.
- Closing the library window hides it to the system tray; right-click the tray icon to quit.
- The wallpaper pauses itself while a fullscreen application such as a game is in front,
  and resumes when it is gone: nothing is drawn that the game covers, and the GPU
  driver's overlay reports the game's frame rate and not the wallpaper's.
- Drag files onto the Dynamic Island at the top-center of the primary display to hold them temporarily.
  - Hover the island to expand it.
  - Click a row to reveal the file in Explorer; drag a row out to drop it into another app.
  - Click the footer to clear the shelf. Files are cleared automatically after 15 minutes of inactivity.
- Settings live in `%APPDATA%\DynamicEngine\settings.json`.

## License

MIT
