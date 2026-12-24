# Dynamic Engine

A free, open-source, low-RAM live wallpaper engine for Windows, written in Rust.

- Video wallpapers (MP4/M4V/MOV/MKV/WMV/AVI) decoded with Windows Media Foundation,
  on the GPU when the graphics driver supports the codec (software fallback otherwise)
- Animated GIF and static image wallpapers (PNG/JPG/JPEG/WEBP/BMP)
- Renders behind the desktop icons through a D3D11 flip-model swapchain, with the GPU
  video processor doing the NV12 conversion and the scaling (no D3D12, no shaders)
- **Dynamic Island**: an always-on-top pill at the top of the screen that temporarily holds files you drop on it. It never copies or moves files; drag files back out, reveal them in Explorer, or let the shelf auto-clear.
- **Desktop clock**: a Mond/Rainmeter-style weekday, date and time widget drawn on the desktop behind the icons and below open windows. Drag it anywhere in the live preview in the settings window, resize it with the Size slider, and pick 12/24-hour time and date format. Quicksand is bundled (OFL); drop `Anurati-Regular.otf` next to the exe, in `fonts/` or in `%APPDATA%\DynamicEngine\fonts` to use the Mond weekday font (otherwise it falls back to Quicksand).
- Fit modes: Fill, Fit, Stretch, Center
- **Taskbar transparency** (Windows 11 22H2+): Clear (fully transparent) or Acrylic (blurred tint), like TranslucentTB. Uses an injected `explorer_tap.dll` to restyle the taskbar's XAML background.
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

Outputs: `target\release\dynamic-engine.exe` and `target\release\explorer_tap.dll`.
Keep `explorer_tap.dll` in the same folder as the executable; the taskbar feature
needs it. A `cargo run` or `cargo build` debug build works from `target\debug\`.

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
- Right-click the tray icon and pick **Transparent taskbar** or **Acrylic taskbar (blur)**
  to restyle the taskbar (click the checked item again to restore Windows' default).
  Turning it off, quitting, or a crash restores the default taskbar; if Explorer restarts,
  the app re-injects automatically. This uses an undocumented Windows API (the same
  approach TranslucentTB uses on recent Windows 11 builds), so some antivirus tools may
  flag it, and Explorer restarts may briefly show the default taskbar.
- The Desktop clock card in the library window shows a live mini-desktop preview: drag
  the clock there to place it, use the Size slider (50–200%) to resize it, and set
  12/24-hour time, date format and visibility. **Desktop clock** in the tray menu toggles it.
  If Explorer restarts the clock stays hidden until the app is restarted (the wallpaper
  recovers by itself).
- Settings live in `%APPDATA%\DynamicEngine\settings.json`.

## License

MIT
