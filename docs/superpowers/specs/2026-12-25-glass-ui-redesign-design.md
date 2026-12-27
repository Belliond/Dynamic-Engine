# Dynamic Engine — Glass UI Redesign (Approach A)

Date: 2026-12-25
Status: proposed (awaiting owner approval)
Supersedes UI parts of `2026-12-21-dynamic-engine-design.md`; the wallpaper engine,
Dynamic Island file shelf, settings storage and tray keep working as built.

## Intent

Replace the current plain library window with the glass interface from
`dynamic_engine.html`: floating glass navbar with the glass-D logo, six tabs
(Overview, Wallpaper, Taskbar, Island, Widgets, System), live desktop preview,
profiles, and real taskbar/island/widget controls. Everything is native
Rust/Slint — no WebView, no HTML, no Electron. Every control in the HTML must
drive a real feature, and the new features must not raise steady-state engine
or CPU load.

## Goals

- Native Slint window matching the HTML palette, layout and six tabs.
- Every HTML feature is real:
  - Four procedural wallpaper scenes (Mist Navy / Gridline / Tide / Drift) drawn by
    a D3D11 pixel shader on the existing engine device; Speed = time scale,
    Blur = extra shader taps, Frame Limit = Present pacing (30/60/120).
  - "My Desktop" scene = the real library wallpaper (video/GIF/image) already
    supported, not a snapshot.
  - Taskbar: Clear / Blur / Acrylic / Opaque through the existing Explorer brush
    injection, with real tint opacity, 5 tint tones, top hairline, and a
    best-effort Floating Dock via XAML diagnostics.
  - Island: Idle / Timer (real 25:00 focus countdown) / Notice (latest app
    activity), alignment left/center/right and top offset, all moving the real
    window; existing file shelf and drop/drag behaviour stay.
  - Desktop widgets as small click-through desktop windows (same technique as the
    Mond clock): real clock/date, real process RAM + system CPU counters, real
    weather (free API, 30-minute cache), real default-output audio peak meter;
    Overlay Opacity applies to the cards.
  - Profiles Work / Gaming / Minimal persisted as real setting bundles; Reset and
    Cycle real; toast messages as in the HTML.
  - System tab: real process RAM, process CPU, native runtime label, real
    telemetry chart, Pause on Fullscreen (real toggle of existing suspend check),
    Launch at Startup (existing HKCU Run registration).
  - Glass-D logo becomes brand mark, window icon and tray icon.
- Low load: procedural shaders only run while a procedural scene is selected and
  the engine is live; video decode is idle then. Widget windows redraw only when
  their text changes; visualizer only while enabled. The preview stage mirrors
  the real engine output (live frames) only while the library window is on
  screen (visible, not minimized, not cloaked, not covered); hidden or minimized
  it does no preview work at all, and refresh stays diff-before-set.

## Non-goals

- HTML/WebView embedding, Tailwind, Chart.js, Inter from a CDN.
- New wallpaper codecs or scene formats beyond the four HTML scenes.
- Multi-monitor widgets/island (primary work area only, as today).
- Changing the desktop clock design, island shelf mechanics or video pipeline.

## Anti-goals

- A fake or simulated number anywhere (telemetry, weather, FPS, countdown).
- Per-frame CPU pixel work for scenes or preview animation while the library
  window is hidden, minimized or covered.
- Network calls or audio meter polling while the related widget is disabled.
- Elevation/UAC prompts without asking.

## Constraints

- Windows only, Rust `x86_64-pc-windows-gnu`, Slint 1.19.1 software renderer,
  single process, existing `windows` 0.62.2 crate set (add only the features
  needed: `Win32_Graphics_Direct3D_Fxc`, `Win32_Media_Audio`,
  `Win32_Networking_WinHttp`, `Win32_System_Performance`).
- Slint software renderer has no `backdrop-filter`; glass is layered translucent
  rects, gradients, borders and rounded corners.
- No new runtime dependencies; fonts (Inter, JetBrains Mono) and logo are repo
  assets.
- Settings file stays `%APPDATA%\DynamicEngine\settings.json`; existing files
  must load with serde defaults (old `taskbar: off|clear|acrylic` still valid).

## Approaches considered

| # | Approach | Trade-off | Verdict |
|---|----------|-----------|---------|
| A | GPU-native + existing native hooks: D3D11 shader scenes on the engine device, real Explorer brushes, real click-through widget windows, real island window | Most code, but zero fake data and no steady-state CPU cost; reuses every existing subsystem | **Chosen by owner** |
| B | Slint-only simulation: draw scenes/widgets in the UI window, taskbar/island as UI preview only | Fast, but controls would not affect the desktop — violates "semua fitur dibuat nyata" | Rejected |
| C | Embedded HTML/WebView (Tauri/WebView2) | Pixel-perfect HTML, but 150–300 MB RAM and a second engine — contradicts low-RAM goal | Rejected |

## Design

### 1. Window shell and navigation

- `LibraryWindow` becomes a frameless Slint window (`no-frame: true`), fixed
  1180×860 logical px, centered on first show, dragged by the navbar with
  `WindowMoveArea` (winit `drag_window`). Custom minimize (native `SW_MINIMIZE`)
  and close (hide to tray, as today) buttons sit at the right of the navbar.
  Window icon = glass-D.
- Background `#050911` with ambient radial gradients and vignette; the workspace
  is one glass pane (radius 24, translucent fill, hairline border) containing the
  active tab; the tab area scrolls vertically.
- Navbar (floating pill): glass-D mark (28 px) + "Dynamic Engine" + "1.4"; pill
  tab track with sliding active indicator: Overview, Wallpaper, Taskbar, Island,
  Widgets, System; module dots on Wallpaper/Taskbar/Island/Widgets (0.85 on,
  0.18 off); right side: telemetry pill (real RAM · process CPU · GPU), profile
  cycle button (Work→Gaming→Minimal), engine master button (Live / Paused with
  dot). Master toggles the existing `paused` setting and sends the existing
  engine pause command; toasts "Engine resumed" / "Engine paused".
- Toast: bottom-center glass pill, auto-hides after 1.9 s, exact HTML strings.
- Palette, radii, font sizes and translucency follow the HTML CSS variables
  (ink #F2F6FC, surfaces white 2.8–10 %, hairlines 7–17 %, moonlight #DCE7F5,
  toggle on rgba(214,228,248,0.88), active choice tile rgba(220,232,248,0.11)
  with border rgba(232,241,252,0.38), slider thumb #F1F5FA).
- Fonts: embed Inter (UI) and JetBrains Mono (mono/numeric) in `assets/fonts`;
  if Slint's variable-weight rendering is unacceptable, fall back to Segoe UI /
  Consolas. UI font sizes match HTML (11–13 px controls, 24 px cards).

### 2. Desktop preview stage (inside the window)

A fixed 960×540 (16:9) stage centered like the reference mirrors the current
settings with real data. While the library window is on screen (visible, not
minimized, not DWM-cloaked and not covered), the stage shows the live engine
output at 20 fps; hidden/minimized/covered it does no preview work and falls
back to static art:

- Backdrop: while live, the engine captures the actual presented frame (media
  blit or procedural scene shader) into an offscreen target sized to the
  stage's physical pixels (960×540 at 100 %, capped at 1920×1080 with the 16:9
  ratio preserved), reads it back non-blocking as RGB8, and the UI draws it as
  one opaque Image over the static art. The engine captures only after the UI
  has consumed the previous frame (shared `unread` flag) and both the engine
  cadence and the UI poll timer are 50 ms, so a stalled or hidden UI never
  causes wasted readbacks or redraws. Live capture is gated by
  `EngineCommand::SetPreview(bool)` / `SetPreviewSize`, so the hidden window
  adds zero engine/CPU work. Fallback (engine not presentable, or preview
  off): static gradient/shape rendering of the selected scene; for "My
  Desktop" a card with the active library wallpaper's name and the wallpaper's
  own image when it is a still image, or a one-shot Windows shell thumbnail for
  videos/GIFs; no fake desktop screenshot.
- Taskbar strip: follows the HTML rules — hidden when scene is My Desktop, the
  taskbar module is on, mode is Clear and Floating is off; module off = opaque
  fallback bar; otherwise tint = selected tone, alpha = Clear `min(opacity,15)%`,
  Opaque 94 %, else `opacity%`; Floating = rounded 16 px pill inset from the
  bottom, Border = 1 px white 16 % (floating) / 14 % (top hairline); Clear/Blur/
  Acrylic/Opaque differ in fill/blur look.
- Island pill: hidden when island module off; top = offset px; left/center/right;
  content by mode: Idle = dot + "idle"; Timer = dot + "Focus" + real `mm:ss`;
  Notice = latest activity title/detail two lines. Clicking the pill cycles
  Idle→Timer→Notice.
- Perf pill (top-right): visible when widgets module is on or scene is My
  Desktop; real values "N fps · gpu X% T°C · cpu Y% · Z ms" ("—" for missing
  GPU).
- Widgets layer: top-left clock (real time + date), top-right CPU/RAM card (real
  system CPU %, app RAM), bottom-left weather (real cached value), bottom-right
  visualizer (real 5 bars from peak meter); layer opacity = module ? opacity/100
  : 0; each card visible only when its widget toggle is on.
- Paused banner "Engine paused" over the stage while `paused`.

Preview bar above stage: "Desktop Preview" + current profile label, profile
segmented control Work/Gaming/Minimal, "Cycle Island" (cycles island mode and
enables island module), "Reset" (Work profile, unpause, all modules on, toast
"Reset to Work").

### 3. Overview tab

Four glass cards (Wallpaper, Taskbar, Dynamic Island, Widgets) each with module
toggle, real description line, and "Configure →" jumping to the tab:

- Wallpaper: `"<Scene name> · <fps> fps"` or "Off".
- Taskbar: `"<Mode> · <opacity>%"` or "Off".
- Island: `"Idle" | "Timer" | "Notice"` or "Off".
- Widgets: `"<n> active"` if any widget on; else "Glass Perf Pill" when scene is
  My Desktop; else "None"; "Off" when module off.

Module toggles map to real behaviour: Wallpaper off hides our desktop window
(Windows wallpaper shows) and idles the engine; Taskbar off restores Explorer's
taskbar; Island off hides the island window (existing `island_enabled`); Widgets
off hides the four overlay widget windows (the existing Mond desktop clock has
its own switch and is not affected).

### 4. Wallpaper tab

- Scene tiles (5): My Desktop (Snapshot → live library), Mist Navy, Gridline,
  Tide, Drift. Clicking a scene selects it and turns the wallpaper module on.
  Selecting any procedural scene unloads the library source (decoder idle).
- Speed slider 0.2–2.5 step 0.1 (`1.0x`), Blur slider 0–16 step 1 (`0 px`),
  Frame Limit select 30/60/120. Speed/blur/fps apply to procedural scenes only;
  library videos keep their own timing.
- Library section (existing feature, restyled glass): Add wallpaper, list rows
  (name, path, Active badge / Play, Remove), fit mode segmented row
  Fill/Fit/Stretch/Center, engine status line and active wallpaper name.
  Selecting a library wallpaper switches the scene to My Desktop.
- Engine: new `Scene` enum (`mydesktop|aurora|grid|waves|stars`) in settings and
  `EngineCommand::SetSceneConfig { scene, speed, blur, fps }`. Renderer gets a
  lazy procedural pipeline: fullscreen triangle VS + one PS compiled per scene
  on first use with `D3DCompile`, constant buffer (time, blur radius,
  resolution). Speed advances time by `dt * speed`; Frame Limit paces Present at
  30/60/120 Hz (`next_due`); Blur adds shader taps (radius scaled from the
  540-px HTML reference to screen height). Scene formulas are ported 1:1 from
  the HTML JS (aurora gradient + 2 radial orbs, grid 30 px lines + centre glow,
  three sine wave fills, 58 drifting stars) in a 540-px-high reference space
  scaled by screen height and aspect. Present pacing is measured to report real
  FPS and frame ms for the perf pill; for My Desktop, paused, or wallpaper module
  off the pill shows "—" for fps and ms instead of guessing.
- When scene is My Desktop: existing source pipeline unchanged. If the library
  has no active wallpaper (or wallpaper module is off), hide the desktop window
  instead of painting black, so the Windows wallpaper shows.

### 5. Taskbar tab

- Mode tiles Clear / Blur / Acrylic / Opaque; clicking a mode turns the taskbar
  module on. Module toggle off = restores Explorer's taskbar
  (`module_taskbar` false); the last chosen mode is kept so turning it back on
  reapplies it.
- Tint Opacity slider 0–95 step 5. Tint Tone: 5 swatches with exact RGB
  Midnight 6,11,21 · Navy 13,24,46 · Slate Blue 20,34,58 · Charcoal 24,30,42 ·
  Frosted Mist 210,225,245. Floating Dock toggle, Top Hairline toggle.
- Effective brush mapping:
  - Clear: SolidColorBrush, alpha = `min(opacity,15)%` of tint.
  - Opaque: SolidColorBrush, alpha 94 % of tint.
  - Blur: AcrylicBrush, TintColor = tint, TintOpacity = `opacity/100`,
    TintLuminosityOpacity = 0 (tinted blur).
  - Acrylic: AcrylicBrush, TintColor = tint, TintOpacity = `opacity/100`,
    TintLuminosityOpacity = 0.85.
  - Top Hairline on: BackgroundStroke = SolidColorBrush white 14 % alpha
    (floating: 16 %); off: transparent (existing behaviour).
  - Floating Dock: best effort through XAML diagnostics on `TaskbarFrame`
    (Margin/Height/CornerRadius) and `BackgroundFill` corner radius, applied
    after the brush. If Explorer rejects any property, log and keep the tint
    (safe fallback); verified live in Explorer before shipping.
- Plumbing: keep one registered message; pack `wparam = mode | (opacity << 4) |
  (floating << 11) | (border << 12)` and keep `lparam = (pid << 32) | rgb`.
  `TaskbarMode` gains Blur and Opaque; `tap.rs` gains the extra brush variants,
  border toggle and floating property writes, tracking applied state so it
  reapplies only when the packed value changes and restores when the module is
  off (sent as mode Off, keeping the last mode in settings).

### 6. Island tab

- Mode tiles Idle / Timer / Notice (clicking turns island module on); Alignment
  Left / Center / Right; Top Offset slider 4–32 step 2 (`12 px`). Module toggle
  = existing `island_enabled`.
- Real window geometry: compact width per mode (Idle ~112, Timer ~168,
  Notice ~264 logical px; expanded shelf stays 380 wide), x from alignment
  (left/right margin 12 px like HTML `left-3/right-3`), y = work-area top +
  offset × DPI. Hit-testing layout mirrors these values.
- Content: Idle dot + "idle"; Timer dot + "Focus" + `mm:ss` from a real 25:00
  countdown started when Timer is selected (ticks only while the island window
  is visible; stays at 00:00 when done); Notice two lines = latest app activity
  (wallpaper changed, taskbar appearance applied, Explorer restart, profile
  applied), default "Dynamic Engine" / "Ready".
- Clicking the compact pill cycles Idle→Timer→Notice (HTML pill click does not
  enable the island module; the "Cycle Island" button does).
  Hover/drag-over still expands the existing file shelf; drop-in, drag-out,
  reveal, clear, auto-clear and right-click menu unchanged. In expanded state
  the shelf header/layout is unchanged.

### 7. Widgets tab

- Module toggle + four widget toggles (Clock & Date, System Counters, Weather,
  Visualizer) + Overlay Opacity slider 25–100 step 5. Toggling any widget turns
  the widgets module on. Clicking a widget toggle never fakes data.
- Desktop widgets: one small click-through Slint window per enabled widget,
  parented to the desktop host like the Mond clock (WS_CHILD, layered colour-key,
  WS_EX_TRANSPARENT|NOACTIVATE), positioned on the primary work area:
  clock top-left, counters top-right, weather bottom-left, visualizer bottom-right,
  20 px margins. Windows are created lazily on first enable and kept hidden while
  off; each window repaints only when its rendered strings/bars change.
  Overlay Opacity scales the card fill/alpha (25–100 %).
  - Clock & Date: live `HH:MM` + "Thursday, 24 Dec 2026" (locale-independent
    English format like HTML), updated once a minute.
  - System Counters: real system CPU % (GetSystemTimes delta, 1 s sample) and
    real process RAM MB (`current_ram_mb`), updated every second.
  - Weather: IP auto-location (`ip-api.com` JSON, city + lat/lon) then current
    weather from `open-meteo.com` (temperature °C + WMO code text) over WinHTTP
    on a worker thread; cached in memory and in
    `%APPDATA%\DynamicEngine\weather.json` for 30 minutes; shows "—" /
    "Weather unavailable" when offline; fetch only while the widget is enabled.
  - Visualizer: 5 bars from `IAudioMeterInformation::GetPeakValue` on the
    default render endpoint (no recording), sampled at 10 Hz only while enabled,
    each bar with slightly different decay/smoothing; no COM call when off.
- GPU utilization/temperature for the perf pill and navbar comes from NVML
  (`nvml.dll`) lazily when available; otherwise "—". Navbar telemetry (RAM,
  process CPU, GPU) and the perf pill poll at 1 Hz only while the settings
  window is visible; no UI polling runs while it is hidden in the tray.
- Existing Mond desktop clock moves into this tab as a "Desktop Clock" pane:
  enable toggle, 24-hour, date format cycle, size slider 50–200 %, and the
  existing work-area mini preview for dragging the clock position (click-through
  on the real desktop stays). Its settings and behaviour are unchanged; it is
  not one of the four HTML widgets, is not counted in "<n> active", is not
  changed by profile bundles, and keeps its own `clock_enabled` switch.

### 8. System tab

- Three cards: Memory = real process private working set (`XX.X MB`), CPU Load =
  real process CPU % (`X.X%`), Runtime = "Native".
- "Live Telemetry" chart (renamed from Simulated Telemetry), caption
  "5s interval": 12 samples every 5 s while the window is visible and the engine
  is not paused; RAM (MB) solid line with 8 % fill, CPU (%) dashed line, colours
  and 1.4–1.6 px stroke from the HTML. Real data exceeds the HTML's simulated
  10–45 MB / 0–3 % axes, so RAM (left) and CPU (right) each get their own
  auto-scaled axis with nice rounded bounds and real tick labels, like the
  HTML's separate `y`/`y1` axes. Drawn with Slint `Path` commands built
  in Rust (CPU dashes generated explicitly; no JS). History starts empty and
  fills with real samples.
- Pause on Fullscreen toggle = new persisted `pause_on_fullscreen` (default
  true), wired to the existing `suspended()` check. Launch at Startup toggle =
  existing `autostart` registry entry (default stays false so no registry write
  happens without the user asking). Both toast "Updated".

### 9. Profiles and settings

- `Profile` enum `work|gaming|minimal` persisted as `profile` (default work).
  Bundles copy the HTML values, minus demo telemetry numbers:
  - Work: scene mydesktop, speed 0.9, blur 0; taskbar clear, opacity 10,
    tint 6,11,21, no floating, no border; island idle, center, offset 12;
    widgets all off, opacity 100.
  - Gaming: scene grid, speed 0.4, blur 4; taskbar clear, 8, 6,11,21, no
    floating/border; island idle, center, 8; widgets telemetry on, opacity 85.
  - Minimal: scene waves, speed 0.6, blur 2; taskbar blur, 28, 13,24,46,
    floating + border; island idle, center, 12; widgets clock on, opacity 90.
  Applying a profile writes all of those to settings, saves, and pushes every
  change to engine/taskbar/island/widgets; toast "<Label> profile". Modules are
  not changed by profile selection (as HTML). Frame limit is not part of the
  bundles (HTML profiles do not set it).
- New `Settings` fields (all `#[serde(default)]` for back-compat):
  `profile`, `module_wallpaper` (true), `module_taskbar` (true), `scene`
  (mydesktop), `scene_speed` (1.0),
  `scene_blur` (0), `frame_limit` (60), `taskbar_opacity` (10), `taskbar_tint`
  ([6,11,21]), `taskbar_floating` (false), `taskbar_border` (false),
  `island_mode` (idle), `island_align` (center), `island_offset` (12),
  `module_widgets` (true), `widget_clock`/`widget_telemetry`/`widget_weather`/
  `widget_visualizer` (false), `widget_opacity` (100), `pause_on_fullscreen`
  (true). Existing `island_enabled` remains the island module flag; existing
  `taskbar` enum gains Blur/Opaque; effective taskbar mode is Off when
  `module_taskbar` is false. `module_taskbar` is authoritative for the on/off
  state: a legacy file with `taskbar:"off"` loads as `module_taskbar=false`
  (the chosen mode is kept as the last mode), toggling the module off preserves
  the last non-off mode, and toggling it on re-applies that mode.
- `AppCore` setters for every control, all save + notify the relevant subsystem;
  widget/telemetry/weather state lives in `AppCore` for the UI refresh.

### 10. Logo, fonts, assets, build

- Convert glass-D webp (1024×1024, bg RGB(6,12,23), content bbox
  314,308–708,716) into: `assets/logo.png` (brand/window icon, transparent or
  bg-matched), `assets/app.ico` (16/32/48/256 for tray + exe), and
  `assets/fonts/Inter*.ttf`, `assets/fonts/JetBrainsMono-Regular.ttf`.
- `build.rs`: add new Slint files and assets to `rerun-if-changed`; compile
  `assets/app.rc` with `windres` (from PATH on the gnu toolchain) to an `.res`
  and link it into the binary (`cargo:rustc-link-arg-bins`) so the exe and tray
  share the icon; if windres is unavailable, fall back to building the tray HICON
  in memory from the PNG/ICO bytes (no build failure).
- `ui/` files: keep `app.slint` as the compile entry exporting `LibraryWindow`,
  `IslandWindow`, `ClockWindow`, `WidgetWindow`; add shared `theme.slint` /
  `components.slint` (toggle, segmented button, choice tile, glass pane/row,
  slider row) and tab components as the builder sees fit. Update
  `ui/island.slint` for mode content/widths and `ui/clock.slint` unchanged.
- `src/`: new `scene` shader code in `wallpaper/renderer.rs` (or a `scenes.rs`
  submodule), `widgets.rs` (window manager + clock/counters/weather/visualizer),
  `telemetry.rs` (process CPU, system CPU, NVML util/temp, chart history),
  `weather.rs` (WinHTTP + JSON parsing), `tap.rs`/`taskbar.rs`/`config.rs`/
  `app.rs`/`island.rs`/`ui.rs`/`tray.rs`/`main.rs` updates.

## What is left to the builder

- Exact Slint file split and component factoring; pixel-level spacing to match
  the HTML screenshots.
- Shader HLSL details, constant-buffer layout and RTV caching; reference-space
  scaling of the HTML canvas formulas.
- XAML property names/values for Floating Dock (verified live in Explorer) and
  the safe fallback path.
- Font weight handling for Inter (variable vs static instances).
- Weather JSON field mapping and error strings; WMO code → text table.
- Widget window sizes/positions in physical pixels and colour-key details.
- Test coverage: settings back-compat/serde, profile bundles, effective
  taskbar alpha/blur mapping, frame pacing, island geometry, chart path/bounds,
  weather parsing, CPU delta calculation.

## Assistant calls (owner did not specify; flagged for correction)

1. Notice mode shows the latest app/engine activity (wallpaper change, taskbar
   applied, Explorer restart, profile applied) instead of the HTML demo
   "cargo build --release".
2. The preview stage mirrors the real desktop output live (video/GIF motion and
   procedural scenes) while the library window is on screen; when hidden or the
   engine is not presentable it falls back to the static scene art / active
   wallpaper card with a one-shot thumbnail, never a fake snapshot.
3. Telemetry samples every 5 s (the HTML caption says 5 s; its JS used 3 s), and
   the chart axes auto-scale because real RAM/CPU exceed the simulated ranges.
4. Wallpaper module off hides our desktop window (Windows wallpaper visible);
   taskbar module off restores Explorer; widgets module off hides widget windows.
5. Perf pill lives in the preview stage and navbar telemetry only, not as a
   desktop overlay; frame limit/speed/blur apply to procedural scenes only.
6. Autostart default stays false (no registry write until toggled), even though
   the HTML toggle starts on.
7. The window is frameless with navbar drag and custom minimize/close; fixed
   1180×860 size (no edge resize) to keep the change small.
8. Timer starts a fresh 25:00 when Timer is selected; countdown state is not
   persisted across restarts.
9. Visualizer samples at 10 Hz only while its widget is enabled.
10. Preview scene art animates only while the library window is on screen, using
    the engine's real output; hidden/minimized/covered the engine preview is
    disabled and the UI timer stops so idle CPU stays at zero. Static art and
    the one-shot thumbnail are the fallback.
11. Mond desktop clock stays independent of the new widgets module and profile
    bundles (own switch, not counted in "<n> active"); "clock" in the profile
    bundles means the new Clock & Date widget.
12. Perf pill shows "—" for fps/ms when no procedural scene is presenting.
13. Navbar/perf-pill telemetry polls at 1 Hz only while the settings window is
    visible; widget counters poll only while their widget is enabled.
14. Telemetry chart uses separate auto-scaled left (RAM) and right (CPU) axes.
15. Legacy `taskbar:"off"` migrates to `module_taskbar=false`; module off keeps
    the last non-off mode in `taskbar`.

## Verification

- `cargo test --release` (new unit tests above), `cargo build --release`,
  deploy to `%LOCALAPPDATA%\Dynamic Engine\`, restart app.
- Visual check against `dynamic_engine.html` (six tabs, preview, profiles,
  toasts, logo, tray icon).
- Live checks: each procedural scene on the real desktop with CPU/GPU readings;
  taskbar Clear/Blur/Acrylic/Opaque + tint/opacity/border/floating (and Explorer
  restart restore); island modes/alignment/offset/countdown/click cycle; each
  widget's real data, weather fetch and offline fallback, visualizer moving with
  audio; system chart real history; fullscreen pause toggle; autostart toggle.
- Steady-state CPU with settings window hidden must stay near the current
  ≈0.5 % baseline.
