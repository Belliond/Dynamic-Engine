# Dynamic Engine — Glass UI Redesign Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the plain library window with the native Slint glass interface from `dynamic_engine.html` (glass-D logo, six tabs, live preview, profiles) where every HTML control drives a real engine/taskbar/island/widget feature, without raising steady-state CPU.

**Architecture:** One process, existing threads (Slint UI + engine + tray + taskbar). New: procedural D3D11 shader scenes on the existing engine device, richer Explorer brush injection (Blur/Opaque/tint/floating), click-through Slint desktop widget windows parented like the Mond clock, WinHTTP weather + audio-peak + CPU/NVML telemetry, and a six-tab frameless Slint window driven by `AppCore` setters.

**Tech Stack:** Rust `x86_64-pc-windows-gnu`, `windows` 0.62.2 (add features `Win32_Graphics_Direct3D_Fxc`, `Win32_Media_Audio`, `Win32_Networking_WinHttp`, `Win32_System_Performance`), `slint` 1.19.1 (software renderer, winit), `serde`/`serde_json`, `image`, `gif`, `anyhow`.

**Spec:** `docs/superpowers/specs/2026-12-25-glass-ui-redesign-design.md` (approved; Approach A).

## Global Constraints

- Windows only; `x86_64-pc-windows-gnu`; build with `$env:Path = "C:\mingw64\bin;$env:USERPROFILE\.cargo\bin;$env:Path"`.
- No WebView/HTML/Electron, no new runtime deps; fonts (Inter, JetBrains Mono) and logo are repo assets.
- Settings stay at `%APPDATA%\DynamicEngine\settings.json`; every new field `#[serde(default)]`; legacy files (incl. `taskbar:"off"`) must load cleanly.
- Never write a fake number anywhere (telemetry, weather, FPS, countdown). "—" when a value is unavailable.
- No polling/network/COM/audio work while its UI or widget is hidden/disabled. Preview scene art is static (no animation timer).
- Never modify `SHELLDLL_DefView` or Explorer's windows; never spawn elevation/UAC prompts.
- Do not touch the NVIDIA overlay path or the desktop clock design.
- Palette: ink `#F2F6FC` (94%), secondary `rgba(196,210,232,0.66)`, tertiary `rgba(154,174,204,0.46)`, window `rgba(9,15,28,0.48)`, rail `rgba(7,12,23,0.34)`, glass `rgba(255,255,255,0.042)`, hover `0.072`, active `0.10`, hairline `0.085`, strong `0.17`, moonlight `#DCE7F5`, page `#050911`, radius 24, toggle-on `rgba(214,228,248,0.88)`, active tile `rgba(220,232,248,0.11)` border `rgba(232,241,252,0.38)`, slider thumb `#F1F5FA`.
- Each task ends with `cargo test --release`, commit, push to `main` (`https://github.com/Belliond/DynamicEngine.git`).

## Review Focus

- Old settings file (no new fields, `taskbar:"off"` or `taskbar:"acrylic"`) loads and behaves: off → `module_taskbar=false` (no injection on upgrade); toggling off preserves last mode; toggling on reapplies it.
- Procedural scene ↔ My Desktop switching: video decode stops when a scene is selected and resumes for My Desktop; no black desktop when My Desktop has no active file or the wallpaper module is off.
- Pause / fullscreen suspend: procedural time and Present pacing stop; perf pill shows "—" for fps/ms whenever not presenting a procedural scene; disabling Pause on Fullscreen stops calling the fullscreen probe.
- Taskbar apply/restore round-trip: appearance reapplied only when the packed value changes; module off restores Explorer's original fill/border and clears floating props; Explorer restart re-injects; Floating Dock failure logs and keeps the tint.
- Island: Idle/Timer/Notice widths, alignment and offset move the real window; pill click cycles mode without enabling the module; hover/drop/expand shelf unchanged; Timer ticks only while visible and stays 00:00.
- Widgets: click-through on the desktop, hidden while off, repaint only on text/bar change; weather fetched only while enabled (30-min cache, offline "—"); visualizer 10 Hz only while enabled; no polling while the settings window is hidden in the tray.
- Settings window hidden in tray → no telemetry/CPU/NVML/UI refresh work.

---

### Task 1: Settings model, profiles, migration

**Files:** `src/config.rs`

**Interfaces (produced):**

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskbarMode { Off, Clear, Blur, Acrylic, Opaque }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scene { Mydesktop, Aurora, Grid, Waves, Stars }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile { Work, Gaming, Minimal }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IslandMode { Idle, Timer, Notice }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IslandAlign { Left, Center, Right }

pub const TASKBAR_TINTS: [(u8, u8, u8); 5] = [
    (6, 11, 21), (13, 24, 46), (20, 34, 58), (24, 30, 42), (210, 225, 245),
];
pub const FRAME_LIMITS: [i32; 3] = [30, 60, 120];
```

New `Settings` fields (appended after existing fields, all `#[serde(default)]`):
`profile: Profile`, `module_wallpaper: bool`, `module_taskbar: bool`, `scene: Scene`, `scene_speed: f32`, `scene_blur: i32`, `frame_limit: i32`, `taskbar_opacity: i32`, `taskbar_tint: [u8; 3]`, `taskbar_floating: bool`, `taskbar_border: bool`, `island_mode: IslandMode`, `island_align: IslandAlign`, `island_offset: i32`, `module_widgets: bool`, `widget_clock: bool`, `widget_telemetry: bool`, `widget_weather: bool`, `widget_visualizer: bool`, `widget_opacity: i32`, `pause_on_fullscreen: bool`.

Defaults (HTML values where the spec names them): `profile=Work`, `module_wallpaper=true`, `module_taskbar=true`, `scene=Mydesktop`, `scene_speed=1.0`, `scene_blur=0`, `frame_limit=60`, `taskbar=Clear`, `taskbar_opacity=10`, `taskbar_tint=[6,11,21]`, `taskbar_floating=false`, `taskbar_border=false`, `island_mode=Idle`, `island_align=Center`, `island_offset=12`, `module_widgets=true`, four widget toggles `false`, `widget_opacity=100`, `pause_on_fullscreen=true`. Existing defaults unchanged (`island_enabled=true`, `clock_enabled=true`, `autostart=false`, `fit=Fill`, `paused=false`, `island_autoclear_secs=900`, `clock_scale=100`, `clock_24h=true`, `clock_date_format=CLOCK_DATE_FORMATS[0]`).

Model rule: `taskbar` stores the **last non-off mode** (never `Off` after load); `module_taskbar` is the authoritative on/off switch.

Methods:
- `Settings::effective_taskbar(&self) -> TaskbarMode` = `if self.module_taskbar { self.taskbar } else { TaskbarMode::Off }`.
- `Settings::set_module_taskbar(&mut self, on: bool)` — if `on && self.taskbar == TaskbarMode::Off { self.taskbar = TaskbarMode::Clear; }`; then `self.module_taskbar = on`.
- `Settings::apply_profile(&mut self, p: Profile)` — sets `profile = p` and writes the bundle; does **not** change `module_*`, `island_enabled`, `frame_limit`, `clock_*`, `autostart`, `pause_on_fullscreen`:
  - Work: scene Mydesktop, speed 0.9, blur 0; taskbar Clear, opacity 10, tint [6,11,21], floating false, border false; island Idle/Center/12; widgets all false, opacity 100.
  - Gaming: scene Grid, speed 0.4, blur 4; taskbar Clear, opacity 8, tint [6,11,21], floating false, border false; island Idle/Center/8; widgets telemetry true, others false, opacity 85.
  - Minimal: scene Waves, speed 0.6, blur 2; taskbar Blur, opacity 28, tint [13,24,46], floating true, border true; island Idle/Center/12; widgets clock true, others false, opacity 90.
- `Settings::migrate_legacy(raw: &str) -> Option<Settings>` — deserialize the file as `serde_json::Value` and as `Settings` (serde defaults fill missing fields). If the raw object has **no** `module_taskbar` key: when raw `taskbar == "off"` → `module_taskbar = false`, `taskbar = Clear` (last-mode fallback, so turning the module on reapplies Clear); otherwise `module_taskbar = true` and the parsed mode is kept. In all cases normalize `taskbar == Off` to `Clear`. `load_from` uses this; a missing/corrupt file returns `Settings::default()`.

**Interfaces (consumed):** existing `Fit`, `CLOCK_*`, `add_wallpaper`, `remove_wallpaper`, `save_to`, `load_from`.

**Tests (TDD, `src/config.rs` `mod tests`):**
- `legacy_file_defaults_new_fields` — `{"fit":"fit","taskbar":"acrylic"}` → `module_taskbar=true`, `taskbar=Acrylic`, `profile=Work`, `scene=Mydesktop`, `frame_limit=60`, `pause_on_fullscreen=true`.
- `legacy_taskbar_off_migrates_to_module_off` — `{"taskbar":"off"}` → `module_taskbar=false`, `taskbar=Clear`, `effective_taskbar()==Off`.
- `new_taskbar_fields_roundtrip` — Blur/Opaque + opacity + tint + floating + border survive save/load.
- `profiles_match_html_bundles` — `apply_profile` for all three asserts every bundle field and that modules/island_enabled/frame_limit/clock fields are untouched.
- `effective_taskbar_off_when_module_off` and `toggle_module_keeps_last_mode` — set Blur, module off → `effective==Off`, `taskbar==Blur`; module on → `effective==Blur`.
- Keep existing 3 tests passing (`roundtrip_save_load` must set expectations consistent with `taskbar` never Off: it sets `Acrylic`, unchanged).

---

### Task 2: Procedural scenes — HLSL, renderer pipeline, engine pacing

**Files:** `src/wallpaper/scenes.rs` (new), `src/wallpaper/renderer.rs`, `src/wallpaper/mod.rs`, `src/ui.rs` (temporary match arm only)

**Interfaces (produced in `scenes.rs`):**

```rust
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SceneConstants { pub time: f32, pub blur: f32, pub ref_w: f32, pub ref_h: f32, pub _pad: [f32; 4] } // 32 bytes

pub fn hlsl(scene: Scene) -> &'static str; // VS + PS for one scene (all four share the VS)
pub fn star_table() -> [(f32, f32, f32, f32, f32); 58]; // (x0, y0, r, a, v), deterministic LCG
pub fn scene_uses_media(scene: Scene) -> bool; // true only for Mydesktop
pub fn advance_scene_time(t: &mut f64, dt: std::time::Duration, speed: f32); // t += dt_secs * speed * 0.6
pub fn frame_interval(fps: i32) -> std::time::Duration; // 1/fps, clamped to FRAME_LIMITS
```

Time scale: HTML advances `t += 0.01 * speed` per 60 fps frame, i.e. `t += 0.6 * speed` per second. `advance_scene_time` matches that so all formulas below use the HTML `t` directly.

Shader conventions:
- VS (`vs_main`, `SV_VertexID`): `float2 uv = float2((id << 1) & 2, id & 2); o.pos = float4(uv.x * 2 - 1, 1 - uv.y * 2, 0, 1); o.uv = uv;` — `uv (0,0)` is the top-left of the screen.
- PS: `float2 p = uv * float2(ref_w, ref_h)` in reference space; `ref_h = 540`, `ref_w = 540 * W / H` (so 16:9 → 960, matching the HTML preview canvas). Output color written directly as sRGB to `B8G8R8A8_UNORM`.
- Blur (`c.blur` = slider 0–16, reference px): when `> 0`, 5-tap average: `0.36 * s(p) + 0.16 * (s(p+d) + s(p-d) + s(p+d2) + s(p-d2))` with `d = (blur, blur)`, `d2 = (blur, -blur)`; `s()` evaluates the scene at the offset point.
- Scene formulas 1:1 from `de_js.txt` lines 988–1062:
  - **Aurora (Mist Navy)**: base linear gradient `#040812` (0) → `#09162B` (0.55) → `#050B16` (1) along `(0,0)→(ref_w,ref_h)`; two radial orbs composited over it (normal alpha, alpha → 0 at radius): `(ref_w*(0.28+0.12*sin(t*0.6)), ref_h*(0.4+0.1*cos(t*0.45)), r=ref_w*0.45, rgba(130,165,215,0.16))` and `(ref_w*(0.72+0.1*cos(t*0.5)), ref_h*(0.34+0.12*sin(t*0.7)), r=ref_w*0.4, rgba(65,98,150,0.18))`.
  - **Grid (Gridline)**: base `#050A14`; `off = fmod(t*14, 30)`; vertical lines at `x = off + 30*i` and horizontal at `y = off*0.6 + 30*i`, 1 reference px wide, `rgba(255,255,255,0.045)` (anti-aliased via `smoothstep`); radial glow centered `(ref_w*0.5, ref_h*0.48)` radius `ref_w*0.55`, `rgba(180,205,238,0.08)` → 0.
  - **Waves (Tide)**: vertical gradient `#040811` → `#0C1B33`; three filled sine layers (fill from the curve down to `y = ref_h`, blended in order): `y = ref_h*base + sin(x*freq + t*2*layer_speed)*amp` with `(0.60, 14, 0.009, 0.8, rgba(165,192,228,0.08))`, `(0.72, 18, 0.007, -0.6, rgba(95,130,180,0.12))`, `(0.84, 10, 0.012, 1.0, rgba(205,222,245,0.07))`.
  - **Stars (Drift)**: vertical gradient `#04070F` → `#091426`; 58 stars from `star_table()`, position `x = frac(x0 - v * 160 * t)`, `y = y0`, disk radius `r` (reference px, ~1 ref px soft edge), color `rgba(224,234,248,a)`. Stars are passed in a static constant buffer `b1` (58 `float4` A = `x0,y0,r,a` + 58 `float4` B = `v,0,0,0`; 1856 bytes); the PS loops the 58 stars with a distance early-out. Loop is GPU-side only.
- `hlsl(scene)` returns the complete source (shared VS string + scene PS string) with `cbuffer Scene : register(b0) { float4 params; }` (`params = time, blur, ref_w, ref_h`) and, for Stars, `cbuffer Stars : register(b1) { float4 star_a[58]; float4 star_b[58]; }`.

**Interfaces (produced in `renderer.rs`):**

New private types: `ScenePipeline { scene: Scene, vs: ID3D11VertexShader, ps: ID3D11PixelShader, cb: ID3D11Buffer, stars: Option<ID3D11Buffer> }`; `rtv: Option<(usize, ID3D11RenderTargetView)>`.

New `Renderer` fields: `scene_pipeline: Option<ScenePipeline>`, `rtv: Option<(usize, ID3D11RenderTargetView)>`.

New methods:
- `pub fn set_scene(&mut self, scene: Scene) -> Result<()>` — `Mydesktop`: drop `scene_pipeline`, clear stage/direct/gpu_src/output_views (media path untouched otherwise). Procedural: if pipeline already for this scene, return; else compile via `D3DCompile(src.as_ptr(), src.len(), None, None, None, "vs_main"/"ps_main", "vs_5_0"/"ps_5_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, Some(&mut blob), Some(&mut errs))` (log `ID3DBlob` error text on failure), create VS/PS, create dynamic 32-byte CB (`D3D11_BIND_CONSTANT_BUFFER`), and for Stars a static 1856-byte CB with `star_table()` initial data.
- `pub fn draw_scene(&mut self, c: SceneConstants) -> Result<()>` — `Map(cb, WRITE_DISCARD)` + copy 32 bytes + `Unmap`; get back buffer, cached RTV (`CreateRenderTargetView`); `OMSetRenderTargets`; `RSSetViewports` full screen; `IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST)`; `VSSetShader`, `PSSetShader`, `PSSetConstantBuffers(0, &[Some(cb)])`, for Stars also slot 1; `Draw(3, 0)`; `swap.Present(1, DXGI_PRESENT(0))`.
- `pub fn is_procedural(&self) -> bool`.
- `clear()` and `resize()` also drop `rtv` (and `scene_pipeline` stays; pipelines are resolution-independent).

**Interfaces (produced in `wallpaper/mod.rs`):**

```rust
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PerfInfo { pub fps: f32, pub frame_ms: f32, pub procedural: bool, pub paused: bool }

pub enum EngineCommand {
    SetWallpaper(Option<String>),
    SetPaused(bool),
    SetFit(Fit),
    SetModuleWallpaper(bool),
    SetSceneConfig { scene: Scene, speed: f32, blur: i32, fps: i32 },
    SetPauseOnFullscreen(bool),
    Shutdown,
}

pub enum EngineStatus { Stopped, Playing(String), Scene(Scene), Paused(String), Error(String) }

pub struct EngineHandle { pub tx: Sender<EngineCommand>, pub status: Arc<Mutex<EngineStatus>>, pub perf: Arc<Mutex<PerfInfo>>, pub join: Mutex<Option<JoinHandle<()>>> }
```

Engine fields added: `scene: Scene`, `module_wallpaper: bool`, `scene_speed: f32`, `scene_blur: i32`, `frame_limit: i32`, `scene_time: f64`, `last_scene_tick: Option<Instant>`, `next_scene_due: Option<Instant>`, `fps_count: u32`, `fps_window: Instant`, `frame_ms_ema: f32`, `pause_on_fullscreen: bool`, `window_shown: bool`.

Rules:
- `refresh_status`: procedural scene & not paused → `EngineStatus::Scene(scene)`; My Desktop uses existing path/status; module off → `Stopped`.
- `ensure_window`: after `Renderer::new`, call `r.set_scene(self.scene)?`; if `scene_uses_media(self.scene)` load `active_path` source, else `source = None`.
- `handle(SetSceneConfig { scene, speed, blur, fps })`: store values (`speed.clamp(0.2,2.5)`, `blur.clamp(0,16)`, `fps` in `FRAME_LIMITS` else 60); if scene changed: set `scene`, `scene_time = 0.0`, `last_scene_tick = None`, `next_scene_due = None`, clear `source` when procedural, `renderer.set_scene(scene)`, load `active_path` when Mydesktop; `dirty = true`; `refresh_status`.
- `handle(SetModuleWallpaper(on))`: store, `dirty = true`, `refresh_status`; hide/show desktop window natively (`ShowWindow(hwnd, SW_HIDE)` / `SW_SHOWNA`) in `tick` based on `presentable()`.
- `handle(SetPauseOnFullscreen(on))`: store; when false reset `fullscreen = false` and skip `fullscreen_app_in_front()`.
- `suspended()`: if `!pause_on_fullscreen` return false immediately (no probe); else existing 1 s probe.
- `presentable()`: `module_wallpaper && !paused && !fullscreen && (scene_uses_media(scene) && active_path.is_some() || !scene_uses_media(scene))`.
- `tick`:
  - heartbeat + ensure_window as today.
  - If `!presentable()`: hide window once if shown (`ShowWindow(SW_HIDE)`); write `PerfInfo { fps: 0.0, frame_ms: 0.0, procedural: false, paused: self.paused || !self.module_wallpaper || self.fullscreen }`; clear `last_scene_tick`/`next_scene_due`; return.
  - Ensure window shown (`SW_SHOWNA`, no activate) once; `window_shown = true`.
  - Procedural: `now = Instant::now()`; `dt = last_scene_tick.map(|t| now - t).unwrap_or_default()`; `advance_scene_time(&mut scene_time, dt, scene_speed)`; `last_scene_tick = Some(now)`; if `next_scene_due.is_none_or(|d| now >= d)` → `let t0 = Instant::now(); renderer.draw_scene(SceneConstants { time: scene_time as f32, blur: scene_blur as f32, ref_w: 540.0 * w / h, ref_h: 540.0, .. })`; `frame_ms_ema = 0.9 * ema + 0.1 * t0.elapsed().as_secs_f32()*1000`; `next_scene_due = Some(now + frame_interval(frame_limit))`; count frames in 1 s window → `fps = count / elapsed`; write `PerfInfo { fps, frame_ms: frame_ms_ema, procedural: true, paused: false }`. On draw error set `last_error`/status as today.
  - My Desktop: existing upload/draw logic unchanged; write `PerfInfo { fps: 0, frame_ms: 0, procedural: false, paused: false }` after a successful draw or when idle.
- `engine_main` sleep: procedural → `next_scene_due - now` capped 50 ms; media → existing `source.next_due()` capped 50 ms; otherwise 50 ms.
- Shutdown: destroy window; status `Stopped`.
- `src/ui.rs` (minimal, keeps the tree compiling until Task 8 rewrites the file): in `refresh_library`, add the arm `EngineStatus::Scene(_) => ("Procedural scene".to_string(), false),` to the status match (lines 189–194). No other `ui.rs` change in this task.

**Tests (`scenes.rs`/`renderer.rs`):**
- `scene_time_scale_matches_html` — 1 s at speed 1.0 → +0.6; speed 2.5 → +1.5; zero dt → unchanged.
- `frame_interval_clamps_to_limits` — 30 → 33.33 ms, 60 → 16.67 ms, 120 → 8.33 ms, 0/999 → 60 fps interval.
- `star_table_is_deterministic` — first star `(x0, y0, r, a, v)` matches fixed expected literals; 58 entries; all in range (`r 0.35..1.75`, `v 0.00015..0.00065`, `a 0.2..0.75`, x0/y0 0..1).
- `only_mydesktop_uses_media` — `scene_uses_media` true only for Mydesktop.
- `renderer` keeps all existing `layout` tests.

---

### Task 3: Taskbar appearance mapping + packing

**Files:** `src/taskbar.rs`, `src/main.rs` (start call), `src/app.rs` (`set_taskbar_mode` only, to keep compiling)

**Interfaces (produced):**

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appearance {
    pub mode: TaskbarMode, // Off = restore Explorer
    pub opacity: i32,      // 0..=95
    pub tint: [u8; 3],
    pub floating: bool,
    pub border: bool,
}
impl Appearance {
    pub fn from_settings(s: &crate::config::Settings) -> Self; // mode = s.effective_taskbar()
    pub fn pack(&self) -> u32;   // wparam
    pub fn unpack(w: u32) -> (u32 /*mode_code*/, i32 /*opacity*/, bool /*floating*/, bool /*border*/);
}
pub fn pack_mode(mode: TaskbarMode) -> u32; // Off=0, Clear=1, Blur=2, Acrylic=3, Opaque=4
pub fn effective_alpha(mode: TaskbarMode, opacity: i32) -> u8; // 0..255
pub fn apply(appearance: Appearance); // stores PACKED atomic, wakes loop
pub fn start(appearance: Appearance); // resets log, stores, spawns thread
pub fn shutdown();
```

Packing (`wparam`): `mode_code` bits 0..3, `opacity` bits 4..10, `floating` bit 11, `border` bit 12. `lparam` unchanged layout: low 32 bits RGB with existing tap decode order `rgb = r | (g << 8) | (b << 16)`, high 32 bits caller pid.

Effective alpha (single source of truth, unit-tested):
- Clear → `round(min(opacity,15) / 100 * 255)`: 10 → 26, 15 → 38, 95 → 38.
- Opaque → `round(0.94 * 255)` = 240.
- Blur / Acrylic → `round(opacity / 100 * 255)`: 28 → 71, 50 → 128.
- Off → 0.

Thread loop: keep `PACKED: AtomicU32`; each iteration load packed appearance; only call `send_appearance(tray, msg, packed, rgb, pid)` when the packed value or tray pid changed; if `mode_code == 0` restore; module off (`mode_code == 0`) sends Off once (restore_pending), then idles at 250 ms. On `result == 1` after a changed packed value, record activity via `core.record_activity("Taskbar", "<Mode> applied")`; on tray pid change `("Explorer restarted", "Taskbar reapplied")`. `start` takes `Appearance`. Remove the hardcoded `color = if mode == 2 { 0x99202020 } else { 0 }` (alpha now travels via mode+opacity; rgb via lparam).

Minimal call-site updates so the tree compiles:
- `main.rs`: `taskbar::start(taskbar::Appearance::from_settings(&settings));`
- `app.rs::set_taskbar_mode(mode)`: if `mode == Off` → `s.set_module_taskbar(false)` else `{ s.taskbar = mode; s.module_taskbar = true; }`; save; `crate::taskbar::apply(Appearance::from_settings(&s))`. (Keeps the tray menu's existing calls working until Task 5.)

**Tests (`taskbar.rs` `mod tests`):**
- `clear_alpha_caps_at_15_percent` — (Clear,10)→26, (Clear,15)→38, (Clear,95)→38.
- `opaque_alpha_is_94_percent` — 240.
- `blur_acrylic_alpha_follows_opacity` — (Blur,28)→71, (Acrylic,50)→128.
- `packing_roundtrip` — pack/unpack recovers mode, opacity, floating, border; literal `wparam` for Clear/10/floating/border == `1 | (10 << 4) | (1 << 11) | (1 << 12)`.
- `off_packs_zero_mode` — Off packs mode code 0 with flags cleared? Keep flags packed but mode 0; restore path ignores flags.
- `rgb_packing_matches_tap_decode` — tint `(6,11,21)` → `0x00150B06`.

---

### Task 4: Explorer tap — brush variants, border toggle, floating dock

**Files:** `src/tap.rs`

**Interfaces (produced):**

New constants/IIDs: `IID_IACRYLICBRUSH2 = GUID::from_u128(0xc9645383_b19e_5ac0_86ff_3d90506dbcda)`, `IID_IVISUALTREESERVICE2 = GUID::from_u128(0x130f5136_ec43_4f61_89c7_9801a36d2e95)`. Add `SysAllocString` to the existing `#[link(name = "oleaut32")]` block.

New vtables:
```rust
#[repr(C)] struct IAcrylicBrushVtbl { base: Base6, background_source: usize, set_background_source: fn(*mut c_void, i32)->HRESULT, tint_color: usize, set_tint_color: fn(*mut c_void, WinColor)->HRESULT, tint_opacity: usize, set_tint_opacity: fn(*mut c_void, f64)->HRESULT, transition: usize, set_transition: usize, fallback: usize, set_fallback: usize }
#[repr(C)] struct IAcrylicBrush2Vtbl { base: Base6, tint_luminosity_opacity: usize, set_tint_luminosity_opacity: fn(*mut c_void, *mut c_void)->HRESULT }
#[repr(C)] struct IVisualTreeService2Vtbl { base: Base6, advise: usize, unadvise: usize, get_enums: usize, create_instance: fn(*mut c_void, *mut u16, *mut u16, *mut u64)->HRESULT, get_property_values_chain: usize, set_property: fn(*mut c_void, u64, u64, u32)->HRESULT, clear_property: fn(*mut c_void, u64, u32)->HRESULT, get_collection_count: usize, get_dispatcher: usize, get_ui_layer: usize, get_application: usize, get_inspectable_from_handle: usize, get_handle_from_inspectable: usize, hit_test: usize, register_instance: usize, get_initialization_data: usize, get_property_index: fn(*mut c_void, u64, PCWSTR, *mut u32)->HRESULT, get_property: usize, replace_resource: usize, render_target_bitmap: usize }
```

State additions:
- `ControlInfo` gains `applied_packed: u32`, `applied_rgb: u32`, `applied_flags: u8` (bit0 floating applied, bit1 border brush applied) — replace `applied_mode`/`applied_color` uses accordingly.
- `TaskbarEntry` gains `frame: u64` (the `TaskbarFrame` handle).
- `State` gains `service2: usize` (cached `IVisualTreeService2*`, released on drop/unadvise if ever) and `floating_applied: bool` per entry (inside `TaskbarEntry`).

`apply_message(taskbar: HWND, packed: u32, rgb: u32, caller_pid: u32) -> isize`:
- Unpack: `mode = packed & 0xF`, `opacity = ((packed >> 4) & 0x7F) as i32`, `floating = (packed >> 11) & 1 != 0`, `border = (packed >> 12) & 1 != 0`.
- `WinColor` tint = `{ a: 255, r: rgb&0xFF, g: (rgb>>8)&0xFF, b: (rgb>>16)&0xFF }`; solid alpha computed from mode+opacity (same formula as host: Clear min(op,15)%, Opaque 94%, Blur/Acrylic opacity% — for Blur/Acrylic the solid fallback uses opacity%).
- Mode 0 (restore): existing background + border original-fill restore; additionally clear floating properties via `IVisualTreeService2::ClearProperty` for `TaskbarFrame.Margin`, `TaskbarFrame.Height`, `BackgroundFill.RadiusX`, `BackgroundFill.RadiusY` (best-effort, log failures, never fail the restore). Return 1 if any restore applied (existing logic).
- Mode 1/4 (Clear/Opaque): `SolidColorBrush` with `WinColor { a: effective_alpha(mode, opacity), r,g,b }`.
- Mode 2/3 (Blur/Acrylic): `AcrylicBrush` factory → `CreateInstance` → QI `IID_IACRYLICBRUSH` → `set_background_source(1)`, `set_tint_color(WinColor { a: 255, r,g,b })`, `set_tint_opacity(opacity as f64 / 100.0)`; QI `IID_IACRYLICBRUSH2` → `PropertyValue::CreateDouble(if mode == 2 { 0.0 } else { 0.85 })` (returns `IInspectable`; pass `insp.as_raw()` as the boxed `IReference<double>` argument, drop after the call) → `set_tint_luminosity_opacity`; then QI `IID_IBRUSH`. Any step failure logs and falls back to `SolidColorBrush` with tint + alpha `opacity%` (safe fallback).
- Border: when `border` on → `SolidColorBrush` white with `a = if floating { 41 } else { 36 }`; when off → existing transparent brush (alpha 0). If `border` is off and nothing was applied before, no border write (existing behavior). Track `applied_flags` so border changes reapply without rebuilding the background when `applied_packed`/`applied_rgb` are unchanged.
- Floating dock (best-effort, after fill): when `floating` on, ensure `service2` (QI `IID_IVISUALTREESERVICE2` on the site, cached in `State`), then for the frame: `CreateInstance("Windows.UI.Xaml.Thickness", "12,12,0,12")` → `GetPropertyIndex(frame, w!("Margin"), &mut idx)` → `SetProperty(frame, thickness, idx)`; `CreateInstance("System.Double", "64")` → `Height`; for background shape handle: `CreateInstance("System.Double", "16")` → `RadiusX` and `RadiusY` (separate instances because `SetProperty` may consume or keep the value; create per property to be safe). Every step logs `"floating <prop> failed hr=..."` and continues on failure (tint stays). When `floating` turns off, `ClearProperty` the same four indexes (best-effort). BSTRs via `SysAllocString` and freed with `SysFreeString` after each call.
- Change detection: skip the background rebuild when `applied_packed == packed && applied_rgb == rgb` and border flags already match; still return 1 when the background fill is currently applied so the host stops re-injecting. Keep existing `current == applied` pointer check as an extra guard.
- `taskbar_subclass_proc`: `wparam.0 as u32` is now the full packed appearance; `lparam` rgb + pid unchanged; call `apply_message(hwnd, packed, rgb, pid)`.
- `watcher_on_change`: when `Taskbar.TaskbarFrame` registers, store `frame = handle` in `TaskbarEntry` (in `register_taskbar`).
- `start_watcher`: after QI `IVISUALTREESERVICE3`, also QI `IID_IVISUALTREESERVICE2` and store it in `State.service2` (addref owned), before advising.

**Pure helpers + tests (`tap.rs` `#[cfg(test)]`):**
- `unpack_appearance_bits` — mode/opacity/floating/border decode from literal wparam.
- `win_color_from_rgb` — `(6,11,21)` → `{ r:6, g:11, b:21 }`; white border alpha 36/41.
- `acrylic_luminosity_values` — Blur → 0.0, Acrylic → 0.85.
- Note: `tap.rs` is the `explorer_tap` cdylib; tests compile as a lib test target (`cargo test --release` runs them).

---

### Task 5: AppCore setters, telemetry, weather

**Files:** `src/app.rs`, `src/telemetry.rs` (new), `src/weather.rs` (new), `src/main.rs` (module decls)

**Interfaces (produced in `telemetry.rs`):**

```rust
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TelemetrySample { pub ram_mb: f64, pub cpu_pct: f64 }

#[derive(Default)]
pub struct TelemetryHistory { /* VecDeque cap 12 */ }
impl TelemetryHistory {
    pub fn push(&mut self, s: TelemetrySample); // drops oldest past 12
    pub fn samples(&self) -> &[TelemetrySample];
    pub fn clear(&mut self);
}

pub struct ProcCpu { /* prev proc FILETIME + wall Instant + ncpus */ }
impl ProcCpu { pub fn new() -> Self; pub fn sample(&mut self) -> f64; } // 0..100, first call 0.0
pub struct SysCpu { /* prev idle/kernel/user u64 */ }
impl SysCpu { pub fn new() -> Self; pub fn sample(&mut self) -> f64; } // 0..100, first call 0.0

pub fn proc_cpu_percent(proc_delta_100ns: u64, wall_delta_100ns: u64, ncpus: u32) -> f64;
pub fn sys_cpu_percent(idle_delta: u64, kernel_delta: u64, user_delta: u64) -> f64;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuInfo { pub util_pct: Option<f64>, pub temp_c: Option<f64> }

pub struct Nvml { /* lazy nvml.dll handle + fn ptrs; load failure is sticky */ }
impl Nvml { pub fn new() -> Self; pub fn query(&mut self) -> GpuInfo; } // fields None when unavailable
```

- `ProcCpu`: `GetProcessTimes(GetCurrentProcess(), &creation, &exit, &kernel, &user)` + `GetSystemInfo` for `dwNumberOfProcessors` (cached) + `Instant::now()` wall delta; `proc_cpu_percent((dk+du)*100ns, wall_100ns, ncpus)` = `(proc / (wall * ncpus)) * 100` clamped 0..100.
- `SysCpu`: `GetSystemTimes(&idle, &kernel, &user)`; deltas; `sys_cpu_percent`: `total = dk + du` (kernel includes idle), `busy = total - di`; `busy / total * 100` clamped 0..100, total 0 → 0.0.
- `Nvml`: `LoadLibraryW("nvml.dll")`, resolve `nvmlInit_v2`, `nvmlDeviceGetHandleByIndex_v2`, `nvmlDeviceGetUtilizationRates`, `nvmlDeviceGetTemperature`, `nvmlShutdown`; init once, device index 0; `query` returns `util_pct` from `NvmlUtilization.gpu`, `temp_c` from `nvmlDeviceGetTemperature(dev, 0, &mut t)`; any error → that field `None`; no retry after load failure.

**Interfaces (produced in `weather.rs`):**

```rust
#[derive(Clone, Debug, PartialEq)]
pub enum WeatherState {
    Disabled,
    Loading,
    Ready { temp_c: f64, city: String, desc: String, fetched_unix: u64 },
    Unavailable,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeatherData { pub city: String, pub lat: f64, pub lon: f64, pub temp_c: f64, pub code: i32, pub fetched_unix: u64 }

pub fn parse_ip_api(json: &str) -> Option<(String, f64, f64)>; // "city", "lat", "lon" (accepts "status":"success" or missing status)
pub fn parse_open_meteo(json: &str) -> Option<(f64, i32)>; // current.temperature_2m, current.weather_code
pub fn wmo_text(code: i32) -> &'static str;
pub fn is_fresh(fetched_unix: u64, now_unix: u64) -> bool; // now - fetched < 1800
pub fn load_cache(path: &Path) -> Option<WeatherData>;
pub fn save_cache(path: &Path, data: &WeatherData);
pub fn fetch() -> anyhow::Result<WeatherData>; // WinHTTP, 3 s connect / 5 s receive
pub fn spawn_refresh(core: Arc<AppCore>, cache_path: PathBuf); // worker thread: load fresh cache → Ready; else Loading → fetch → save → Ready/Unavailable
```

- `wmo_text`: 0 "Clear", 1 "Mainly clear", 2 "Partly cloudy", 3 "Overcast", 45/48 "Fog", 51/53/55 "Drizzle", 56/57 "Freezing drizzle", 61/63/65 "Rain", 66/67 "Freezing rain", 71/73/75 "Snow", 77 "Snow grains", 80/81/82 "Showers", 85/86 "Snow showers", 95 "Thunderstorm", 96/99 "Thunderstorm with hail", else "Unknown".
- Cache file: `%APPDATA%\DynamicEngine\weather.json` (`config_dir().join("weather.json")`), JSON `WeatherData`.
- WinHTTP: `WinHttpOpen(w!("DynamicEngine/1.4"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0)`, `WinHttpSetTimeouts(3000, 3000, 3000, 5000)`, `WinHttpConnect(..., w!("ip-api.com"), 80, 0)` / `w!("api.open-meteo.com"), 443, 0`, `WinHttpOpenRequest(..., w!("GET"), path, None, None, None, flags)` (`WINHTTP_FLAG_SECURE` for open-meteo), `WinHttpSendRequest`, `WinHttpReceiveResponse`, `WinHttpQueryHeaders(WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, ...)` must be 200, `WinHttpReadData` loop capped 64 KB, close every handle on every path. Paths: `/json/?fields=city,lat,lon` and `/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,weather_code`. Parse with `serde_json::Value`.
- No network calls unless `spawn_refresh` is called by the widgets module while the weather widget is enabled (Task 7). Never called at startup when the widget is off.

**Interfaces (produced in `app.rs`):**

`AppCore` gains:
```rust
pub activity: Mutex<(String, String)>,
pub telemetry: Mutex<AppTelemetry>,
pub weather: Mutex<WeatherState>,
pub visualizer: Mutex<[f32; 5]>,
pub toast: Mutex<Option<(String, Instant)>>,
pub island_timer_secs: AtomicU32, // init 1500; island publishes remaining seconds, UI preview reads it
```
```rust
pub struct AppTelemetry { pub proc_cpu: ProcCpu, pub sys_cpu: SysCpu, pub nvml: Nvml, pub ram_mb: f64, pub cpu_pct: f64, pub gpu: GpuInfo, pub history: TelemetryHistory, pub last_sample: Option<Instant>, pub last_chart_push: Option<Instant> }
```

New methods (all lock settings, save via `save_locked`, then notify):
- `set_module_wallpaper(bool)` → save + `EngineCommand::SetModuleWallpaper(on)`.
- `set_scene(Scene)` → `scene = sc; module_wallpaper = true;` save + send `SetModuleWallpaper(true)` + `SetSceneConfig` (current speed/blur/fps).
- `set_scene_speed(f32)` (clamp 0.2..=2.5), `set_scene_blur(i32)` (0..=16), `set_frame_limit(i32)` (nearest of 30/60/120) → save + `SetSceneConfig`.
- `set_module_taskbar(bool)` → `s.set_module_taskbar(on)`; save; `taskbar::apply(Appearance::from_settings(&s))`.
- `set_taskbar_mode(TaskbarMode)` → already updated in Task 3; no change in this task.
- `set_taskbar_opacity(i32)` (clamp 0..=95), `set_taskbar_tint([u8;3])` (clamp each 0..=255), `set_taskbar_floating(bool)`, `set_taskbar_border(bool)` → save + apply.
- `set_profile(Profile)` → `s.apply_profile(p)`; save; send engine `SetSceneConfig`, taskbar apply, widgets unchanged except settings (widgets module reads settings each tick); `activity = (format!("{} profile", label), "Applied")`; `toast = Some((format!("{} profile", label), now))`.
- `cycle_profile()` → next Work→Gaming→Minimal→Work then `set_profile`.
- `reset_to_work()` → `apply_profile(Work)`; `paused=false`; `module_wallpaper=true`; `module_taskbar=true`; `module_widgets=true`; `island_enabled=true`; save; send all commands (paused, module, scene config, taskbar apply); activity ("Reset to Work", "All modules on"); toast "Reset to Work".
- `set_island_enabled(bool)` (existing; keeps save), `set_island_mode(IslandMode)`, `set_island_align(IslandAlign)`, `set_island_offset(i32)` (clamp 4..=32) → save.
- `cycle_island_mode(&self, enable: bool)` → Idle→Timer→Notice→Idle; if `enable` set `island_enabled = true`; save. (Timer reset is detected by the island module when `island_mode` changes to Timer.)
- `set_module_widgets(bool)`, `set_widget_clock(bool)`, `set_widget_telemetry(bool)`, `set_widget_weather(bool)`, `set_widget_visualizer(bool)` — widget setters force `module_widgets = true`; save.
- `set_widget_opacity(i32)` (clamp 25..=100) → save.
- `set_pause_on_fullscreen(bool)` → save + `EngineCommand::SetPauseOnFullscreen(on)` + toast "Updated".
- `set_autostart(bool)` (existing; add toast "Updated" on success).
- `set_paused(bool)` (existing; add toast "Engine resumed"/"Engine paused").
- `record_activity(title, detail)` → sets `activity`.
- Taskbar activity hook (Ruling, from Task 3 review): `taskbar::set_activity_core(Arc<AppCore>)` stores a `OnceLock<Weak<AppCore>>`; the taskbar loop calls `record_activity("Taskbar", "<Mode> applied")` on `result == 1` after a changed packed value and `("Explorer restarted", "Taskbar reapplied")` on tray pid change when the hook is set. Task 10 calls `taskbar::set_activity_core(core.clone())` right after `AppCore::new`. Also in this task: `add_wallpaper`/`select_wallpaper`/`remove_wallpaper` record `("Wallpaper", "<display_name>")` activity when the active wallpaper changes (spec line 361: Notice shows wallpaper change, taskbar applied, Explorer restart, profile applied).
- `take_toast(now) -> Option<String>` → returns text when set and clears it after 1.9 s (used by UI refresh; returns the text on the tick it appears, and refreshes expiry). Simpler: `toast_text(&self, now) -> Option<String>` returns `Some(text)` while `now - at < 1900 ms`, else clears and returns `None`. `show_toast(msg)` sets it.
- `sample_telemetry(&self, now: Instant)` — if `last_sample` < 1 s ago return; sample proc CPU, sys CPU, NVML, RAM; store; if `now - last_chart_push >= 5 s` (or none) and `!paused` push `TelemetrySample { ram_mb, cpu_pct: proc_cpu }` to history and update `last_chart_push`; when paused, don't push samples (history frozen) but still update cards? Design: chart samples while visible and engine not paused. Keep cards updating at 1 Hz, chart push only when not paused.
- `sample_widget_counters(&self, now: Instant)` — 1 s cadence independent of the UI; updates a `WidgetCounters { cpu_pct, ram_mb }` snapshot in `AppTelemetry` (reuse `sys_cpu` + RAM) for the counters widget. Implement as its own `last_widget_sample: Option<Instant>` and fields `widget_cpu_pct`, `widget_ram_mb`.

**Tests:**
- `telemetry.rs`: `proc_cpu_delta_math` (0 delta → 0; 1 s CPU over 1 s wall on 4 CPUs → 25.0; clamp at 100), `sys_cpu_delta_math` (all idle → 0; kernel=user=idle=0 → 0; busy all → 100), `history_caps_at_12`, `nvml_absent_is_none` (construct via a failing path helper `Nvml::from_library(None)` → both fields None, no panic).
- `weather.rs`: `wmo_table_maps_common_codes`, `parse_ip_api_extracts_city_lat_lon`, `parse_open_meteo_extracts_temp_and_code`, `parse_handles_missing_fields` → None, `cache_is_fresh_for_30_minutes` (`is_fresh(1000, 1000+1799)` true, `+1800` false, future timestamp false).
- `app.rs`: `profile_switch_saves_and_sends_scene_config` (dummy engine channel; asserts saved settings + received `SetSceneConfig` fields), `reset_to_work_enables_all_modules`, `cycle_island_mode_order_and_optional_enable`, `widget_toggle_enables_module`, `toast_expires_after_1900ms` (injected `Instant`).

---

### Task 6: Island modes, alignment, offset, countdown

**Files:** `src/island.rs`, `ui/island.slint`

**Geometry (logical px; mirrored in Slint):**
`COMPACT_H = 40`, `COMPACT_W_IDLE = 112`, `COMPACT_W_TIMER = 168`, `COMPACT_W_NOTICE = 264`, `EXPAND_W = 380`, `SIDE_MARGIN = 12`, `PAD/HEADER_H/ROW_H/MORE_H/EMPTY_H/FOOTER_H/MAX_VISIBLE` unchanged. Top offset from `settings.island_offset` (4..=32, replaces `TOP_MARGIN`).

**Interfaces (produced):**
- Pure helpers: `pub(crate) fn compact_width(mode: IslandMode) -> f32`; `pub(crate) fn aligned_x(work_x: i32, work_w: i32, width_px: i32, align: IslandAlign, scale: f32) -> i32` (Left: `work_x + round(12*scale)`; Right: `work_x + work_w - width_px - round(12*scale)`; Center: `work_x + (work_w - width_px)/2`); `pub(crate) fn countdown_text(remaining_secs: u32) -> String` (`mm:ss`, clamp 0..1500); `pub(crate) fn next_mode(mode: IslandMode) -> IslandMode` (Idle→Timer→Notice→Idle).
- `IslandCtx` adds: `timer_remaining: Cell<u32>` (starts 1500), `timer_running: Cell<bool>`, `last_tick: Cell<Option<Instant>>`, `last_mode: Cell<IslandMode>`, `last_activity: RefCell<(String, String)>`, `applied` gains `mode: i32`, `timer_text: String`, `notice_title: String`, `notice_detail: String`.
- Countdown: in `tick`, when settings `island_mode` changes to Timer → `timer_remaining = 1500; timer_running = true; last_tick = Some(now)`; leaving Timer → `timer_running = false`. While visible, enabled and `timer_running` and mode Timer: subtract elapsed since `last_tick` (whole seconds, saturating), floor at 0; at 0 `timer_running = false`; always set `last_tick = Some(now)` when visible (so hidden time is not subtracted; on re-show reset `last_tick = Some(now)`). Timer text `countdown_text(timer_remaining)`.
- Notice strings: snapshot `core.activity`.
- Publish countdown: whenever `timer_remaining` changes (and once when Timer is entered), `self.core.island_timer_secs.store(self.timer_remaining.get(), Ordering::Relaxed)`. This is the only interface Task 8 reads for the preview timer.
- `tick` geometry: `width = if expanded { EXPAND_W } else { compact_width(settings.island_mode) }`; `x = aligned_x(wx, ww, width_px, settings.island_align, scale)`; `y = wy + (settings.island_offset as f32 * scale).round() as i32`.
- Diff `Applied` gains mode/timer/notice; push only changed properties (`window.set_mode`, `set_timer_text`, `set_notice_title`, `set_notice_detail`, `set_win_width/height`); reposition when x/y/width/height/scale changed.
- Click cycling: add `ClickAction::Cycle`. `on_lbutton_down`: if expanded → existing `hit_action`; if `hit_action` is `None` and the click is in the header band (`y < PAD + HEADER_H`) → `Pending { action: Cycle, start }`; if not expanded → `Pending { action: Cycle, start }` (anywhere on the compact pill). `on_lbutton_up`: existing behavior for Reveal/Remove/ClearAll; for Cycle, if the cursor moved less than the drag threshold from `start` → `self.core.cycle_island_mode(false)` (never enables the module). `on_mouse_move` only starts shelf drag for Reveal. `WM_LBUTTONDOWN` when collapsed must call `on_lbutton_down` (remove the early return for `!expanded`; it now records Cycle) and set capture? No capture needed for a click; capture only when a shelf action is pending (existing code). Keep hover expand/collapse, drag-over, OLE drop/drag, right-click menu unchanged.
- `ui/island.slint`: new properties `in-out property <int> mode: 0;` (0 Idle, 1 Timer, 2 Notice), `in-out property <string> timer-text: "25:00";`, `in-out property <string> notice-title: "Dynamic Engine";`, `in-out property <string> notice-detail: "Ready";`. Compact content by mode: Idle = 6 px dot + mono "idle" (10.5 px, white 75%); Timer = dot + "Focus" (10.5 px, white 60%) + mono `timer-text` (11 px, white 95%); Notice = two-line left-aligned block: title mono 10.5 px white 95%, detail 9 px white 50%. Compact pill: background `#060B15c7` (78%), 1 px border white 14% (`#ffffff24`), radius 20, no shadow (software renderer). Expanded shelf layout unchanged. Default `default-font-family: "Inter"`; mono uses "JetBrains Mono" (Task 9 fonts; until then falls back to default).

**Tests (`island.rs`):**
- `compact_widths_per_mode` — 112 / 168 / 264.
- `alignment_x_positions` — work (0,0,1920,1040): width 112 @1.0 → Left 12, Right 1796, Center 904; width 140 @1.25 → Left 15, Right 1765, Center 890.
- `offset_uses_setting_and_scale` — y formula `wy + round(offset*scale)`: 8@1.0 → 8; 12@1.25 → 15.
- `countdown_text_formats_and_clamps` — 1500→"25:00", 1439→"23:59", 0→"00:00", 5000→"00:00".
- `mode_cycle_order` — Idle→Timer→Notice→Idle.

---

### Task 7: Desktop widgets + weather worker + visualizer

**Files:** `src/widgets.rs` (new), `ui/widgets.slint` (new), `ui/app.slint` (export `WidgetWindow`), `src/main.rs` (module decl + create/drop)

**Interfaces (produced in `widgets.rs`):**

```rust
pub struct Widgets { /* ctx: Arc<WidgetsCtx>, _timer: Timer */ }
impl Widgets { pub fn new(core: Arc<AppCore>) -> anyhow::Result<Self>; }
pub fn next_bars(prev: [f32; 5], peak: f32) -> [f32; 5]; // pure, tested
pub fn widget_rects(work: (i32, i32, i32, i32), scale: f32) -> [(i32, i32, i32, i32); 4]; // clock, counters, weather, visualizer (x,y,w,h) in physical px
pub fn clock_lines(t: &SYSTEMTIME) -> (String, String); // "HH:MM", "Thursday, 24 Dec 2026"
```

- `ui/widgets.slint` (new): exports `WidgetWindow`; Task 7 also adds `import { WidgetWindow } from "widgets.slint";` and `WidgetWindow` to the `export { … }` list in `ui/app.slint` so `crate::WidgetWindow` resolves before Task 8.
- `ui/widgets.slint` exports `WidgetWindow` (inherits `Window`, `no-frame: true`, `background: #000000` for the color key, `width/height` from properties):
  - `in-out property <int> kind: 0;` (0 clock, 1 counters, 2 weather, 3 visualizer)
  - `in-out property <string> line1: ""; in-out property <string> line2: "";`
  - `in-out property <float> cpu-pct: 0; in-out property <string> ram-text: "0 MB";`
  - `in-out property <string> temp-text: "—"; in-out property <string> weather-line: "Weather";`
  - `in-out property <[float]> bars: [0.0, 0.0, 0.0, 0.0, 0.0];`
  - `in-out property <float> card-opacity: 1.0;`
  - Cards: radius 12, fill `#060B15` at 42% (`#060B156b`), 1 px border white 10%; the whole card `Rectangle` has `opacity: root.card-opacity` (matches HTML layer opacity semantics). Text: clock line1 28 px light white 95%, line2 10.5 px white 55%; counters mono 10.5 px (CPU label white 50% / value white 90%, 2 px bar track white 15% + fill white 80% width `cpu-pct%`, RAM label/value); weather temp 14 px medium white 95%, line 10 px white 50%; visualizer 5 bars 2 px wide, heights `max(3px, 28px * bar)`, colors white 75/55/85/60/45%, radius 1 px, bottom-aligned.
- Window sizes (logical px, scaled by DPI): clock 220×86, counters 150×86, weather 200×74, visualizer 92×44; 20 px margin from the primary work-area edges (physical: `round(20*scale)`):
  - clock top-left `(wx+m, wy+m)`, counters top-right `(wx+ww-w-m, wy+m)`, weather bottom-left `(wx+m, wy+wh-h-m)`, visualizer bottom-right `(wx+ww-w-m, wy+wh-h-m)`.
- Each window uses the exact `clock.rs` attach pattern: create `WidgetWindow` lazily on first enable (not at startup), `show()` then `hide()` before event loop, `ShowWindow(SW_HIDE)`, strip caption/popup styles, add `WS_CHILD | WS_CLIPSIBLINGS`, ex-style `WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED`, `SetParent(host.hwnd)`, `SetLayeredWindowAttributes(COLORREF(0), 255, LWA_COLORKEY)`; position with `SetWindowPos(host.behind, x - origin.x, y - origin.y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED)`; recreate if `!IsWindow(hwnd)` (host restart); hide via `ShowWindow(SW_HIDE)` when its toggle or `module_widgets` is off; never call Slint `show()`/`hide()` after attach.
- Tick (Slint `Timer` 200 ms on the UI thread): read settings snapshot; if `!module_widgets` hide all four and return; for each widget: lazily create if enabled; show/hide on toggle change; update only changed properties.
  - Clock: `clock_lines(GetLocalTime())`; diff `line1`/`line2` (changes once a minute).
  - Counters: if enabled and 1 s since last sample → `core.sample_widget_counters(now)`; read `widget_cpu_pct`/`widget_ram_mb`; diff `cpu-pct`, `ram-text` (`"{:.0} MB"`).
  - Weather: if enabled and `core.weather` is `Disabled` → set `Loading` and `weather::spawn_refresh(core.clone(), config_dir().join("weather.json"))` (only once per enable; a `refresh_requested` flag resets when the widget is turned off). If disabled → set `Disabled` (no fetch). Display: `Ready` → `temp-text = format!("{:.0}°C", temp_c)`, `weather-line = format!("{} · {}", city, desc)`; `Loading` → "—" / "Weather"; `Unavailable` → "—" / "Weather unavailable". Diff all.
  - Visualizer: if enabled → every 100 ms sample default render endpoint peak; `next_bars(prev, peak)`; push `bars` only when any bar changed by > 0.005; if disabled → release COM device, stop sampling, push zeros once. `next_bars`: `bar[i] = max(peak * gain[i], prev[i] * 0.82)` with gains `[1.0, 0.72, 0.9, 0.62, 0.5]`, clamp 0..1; if `peak <= 0` only decay.
  - Visualizer COM: `CoCreateInstance(&CLSID_MMDeviceEnumerator, None, CLSCTX_ALL)` (CLSID `BCDE0395-E52F-467C-8E3D-C4579291692E`; `IMMDeviceEnumerator` IID `a95664d2-9614-4f35-a746-de8db63617e6`), `GetDefaultAudioEndpoint(eRender, eConsole)`, `Activate::<IAudioMeterInformation>(CLSCTX_ALL, None)`, `GetPeakValue()` → f32; keep the meter/device cached while enabled and drop on disable or error; never call when off.
  - Card opacity: `if module_widgets { widget_opacity as f32 / 100.0 } else { 0.0 }`; diff.
- `main.rs`: `mod widgets; mod telemetry; mod weather;`; create `let widgets = widgets::Widgets::new(core.clone())?;` after `clock`, drop before joining the engine.

**Tests (`widgets.rs`):**
- `bar_smoothing_tracks_peak_and_decays` — zeros + peak 1.0 → gains; then peak 0.0 → each × 0.82; clamped to 1.0.
- `widget_rects_use_20px_margins` — work (0,0,1920,1040), scale 1.0: clock (20,20,220,86); counters (1750,20,150,86); weather (20,946,200,74); visualizer (1808,976,92,44); at scale 1.25 margins 25 and sizes scaled.
- `clock_lines_format_english` — `SYSTEMTIME` 2026-12-24 22:04 Thursday → ("22:04", "Thursday, 24 Dec 2026"); midnight → "00:00".

---

### Task 8: Glass UI — theme, components, six tabs, static preview, chart

**Files:** `ui/theme.slint` (new), `ui/components.slint` (new), `ui/library.slint` (rewrite), `ui/app.slint` (exports), `ui/widgets.slint` (Task 7), `src/ui.rs` (rewrite), `src/telemetry.rs` (chart helpers), `src/clock.rs` (unchanged behavior)

**Slint structure (produced):**
- `ui/theme.slint`: global `Theme` with palette colors from Global Constraints and `font-ui: "Inter"`, `font-mono: "JetBrains Mono"`. No font imports yet: Tasks 6–8 reference the family names only, so they fall back to system fonts until Task 9 copies the files into `assets/fonts/` and adds the four `import "../assets/fonts/…ttf";` lines at the top of `ui/theme.slint`. Ordering is deliberate: the tree compiles at every task boundary.
- `ui/components.slint`: `GlassPane`, `GlassRow`, `Toggle` (34×19, 13 px knob, on bg `rgba(214,228,248,0.88)`, knob `#0A1322`, animated 0.2 s), `Segmented` (track + active pill), `ChoiceTile` (radius 12; idle bg white 3% border 7.5%; active bg `rgba(220,232,248,0.11)` border `rgba(232,241,252,0.38)`), `SliderRow` (label left, mono value right, 3 px track white 14%, 13 px `#F1F5FA` thumb, drag via TouchArea), `PillButton`, `TabButton` (label + optional 4 px module dot 0.85 on / 0.18 off), `CardLabel`.
- `LibraryWindow` (`ui/library.slint`): `title: "Dynamic Engine"`, `no-frame: true`, fixed `width: 1180px; height: 860px;`, `background: #050911`, `default-font-family: Theme.font-ui`, `default-font-size: 13px`, `icon: @image-url("../assets/logo.png")`.
  - Ambient background: vertical gradient `rgba(6,11,21,0.42)` → `rgba(5,9,17,0.68)` + radial `@radial-gradient(ellipse at 50% 0%, rgba(160,190,230,0.06), transparent 60%)` (verify Slint gradient syntax compiles; if unsupported, substitute a soft translucent rounded rect at the top).
  - Navbar (`Rectangle`, radius 999 px, fill `rgba(11,18,32,0.56)`, border white 11%, height ~52 px, margins 16 px): first child `WindowMoveArea { enabled: true; }` (full navbar size) for drag; interactive children layered above it:
    - Brand: 28×28 logo image (`@image-url("../assets/logo.png")`) + "Dynamic Engine" (13 px, 500, ink) + "1.4" (10 px mono, white 35%).
    - Pill track (bg white 4%, border white 8%, padding 3 px, radius 999) with 6 `TabButton`s (Overview, Wallpaper, Taskbar, Island, Widgets, System); active indicator `Rectangle` positioned by `x: tab-x`, width `tab-w`, animated 0.34 s; module dots on Wallpaper/Taskbar/Island/Widgets.
    - Telemetry pill (10.5 px mono): `<ram> MB · <cpu>% · gpu <—|n%>` (hidden below 1000 px logical width via conditional).
    - Profile cycle button (label = current profile) → callback `cycle-profile-clicked`.
    - Engine master button: 6 px dot (`#DCE7F5` live / white 30% paused) + "Live"/"Paused" → callback `engine-master-clicked`.
    - Custom minimize `–` and close `×` buttons (right end) → callbacks `minimize-clicked`, `close-clicked`.
  - Workspace: glass pane (radius 24, fill `rgba(9,15,28,0.48)`, border white 11%) filling the rest; inside a `ScrollView` (transparent) containing the preview section and the active tab.
  - Preview bar: "Desktop Preview" 13 px 500 + profile label 11 px mono white 40%; right: segmented Work/Gaming/Minimal (calls `profile-chosen(int)`), "Cycle Island" pill (calls `cycle-island-clicked`), "Reset" (calls `reset-clicked`).
  - Stage (16:9, max 960 px wide, centered, radius 16, border white 10%, bg `#050911`, `clip: true`), static:
    - Scene art: procedural static renders (no Timer): Aurora = gradient `#040812→#09162B→#050B16` + two radial translucent orbs; Grid = `#050A14` + grid lines (repeated 1 px rects every 30 px or `Path`); Waves = `#040811→#0C1B33` + three sine `Path` fills; Stars = `#04070F→#091426` + fixed small dots. My Desktop = card showing active wallpaper name + "My Desktop · live wallpaper"; if the active file is a still image (`png/jpg/jpeg/webp/bmp`), show it cover-fitted (Rust loads it with `slint::Image::load_from_path` only when the active path changes and the window is visible).
    - Taskbar strip (bottom): hidden when `scene == Mydesktop && module_taskbar && mode == Clear && !floating`; module off → fill `rgba(10,16,28,0.92)` + 1 px top border white 8%; else fill = selected tint with alpha Clear `min(opacity,15)%`, Opaque 94%, else `opacity%`; floating → inset 12 px sides, bottom 10 px, height 40, radius 16, max-width 384, border white 16% when border; non-floating → full width, height 44, top border white 14% when border; Blur/Acrylic distinguished by a soft lighter overlay (no backdrop blur in software). Content: 5 app squares (24 px) centered, clock `HH:MM` + `dd/MM/yyyy` right (mono 9.5 px), small temp left when weather ready.
    - Island pill: hidden when island module off; `y = offset px`; Left x=12, Right x=`stage.width - pill.width - 12`, Center centered; content per mode (Idle dot + "idle"; Timer dot + "Focus" + real `timer-text`; Notice two lines from `notice-title`/`notice-detail`); pill fill `#060B15c7`, border white 14%; click → `island-cycle-clicked` (cycles mode, does not enable module).
    - Perf pill (top-right): visible when `module_widgets || scene == Mydesktop`; text `<fps> fps · gpu <util>% <temp>°C · cpu <n>% · <ms> ms`; fps/ms "—" when `!perf.procedural` or paused; gpu "—" when NVML unavailable; cpu = system CPU % (from `AppTelemetry`? navbar shows process CPU; perf pill cpu uses `SysCpu` sample — expose `sys_cpu_pct` in `AppTelemetry`).
    - Widgets layer (`opacity: module_widgets ? widget_opacity/100 : 0`, pointer-events none): clock card top-left (`HH:MM` 30 px light + `Thursday, 24 Dec 2026` 10.5 px white 55%), counters top-right (CPU %, 2 px bar, RAM MB, mono 10.5 px), weather bottom-left (temp + `<city> · <desc>`), visualizer bottom-right (5 bars from `core.visualizer`, heights scaled), each visible only when its toggle is on; card fill `#060B156b`, border white 10%, radius 12.
    - Paused banner: when `paused`, full-stage overlay `rgba(5,9,17,0.60)` with pill "Engine paused" (white 85%, 12 px).
  - Overview tab: 4 cards (Wallpaper, Taskbar, Dynamic Island, Widgets) each with toggle, description, "Configure →" (`jump-tab(int)`): descriptions exactly `"<Scene name> · <fps> fps"` / `"Off"`; `"<Mode> · <opacity>%"` / `"Off"`; `Idle|Timer|Notice` / `"Off"`; `"<n> active"` / `"Glass Perf Pill"` (scene My Desktop) / `"None"` / `"Off"`. Scene names: My Desktop, Mist Navy, Gridline, Tide, Drift.
  - Wallpaper tab: 5 scene tiles (name + sub Snapshot/Fluid/Minimal/Waves/Particles, preview swatch), Speed 0.2–2.5 step 0.1 (`1.0x`), Blur 0–16 step 1 (`0 px`), Frame Limit 30/60/120 selector; Library pane: "Add wallpaper" button, rows (`WallpaperRow` name/path + Active badge or Play + Remove), fit segmented Fill/Fit/Stretch/Center, engine status line + active name.
  - Taskbar tab: 4 mode tiles Clear/Blur/Acrylic/Opaque; Tint Opacity 0–95 step 5; 5 tint swatches (Midnight/Navy/Slate Blue/Charcoal/Frosted Mist, selected ring white 80%); Floating Dock row ("Bentuk dock melayang membulat"), Top Hairline row ("Garis tepi kaca tipis di atas taskbar").
  - Island tab: 3 mode tiles with subtitles (Minimal pill / Focus session / Build alert), Alignment segmented Left/Center/Right, Top Offset 4–32 step 2.
  - Widgets tab: module toggle, 4 rows (Clock & Date / Top left; System Counters / CPU & RAM readout; Weather / Bottom left; Visualizer / Minimal bars), Overlay Opacity 25–100 step 5; "Desktop Clock" pane (existing Mond clock: enable, 24-hour, date format cycle, size 50–200 %, work-area mini preview with `ClockView` and drag).
  - System tab: cards Memory (`XX.X MB`), CPU Load (`X.X%`), Runtime (`Native`); "Live Telemetry" + "5s interval" + chart; Pause on Fullscreen row ("Hentikan animasi saat bermain game"), Launch at Startup row ("Mulai senyap di system tray").
  - Toast: bottom-center glass pill, visible while `toast-text != ""`, 1.9 s (driven by Rust expiry).
- `ui/app.slint`: `import` + `export { LibraryWindow, IslandWindow, ClockWindow, WidgetWindow, WallpaperRow }`. Note: `WidgetWindow` is created in Task 7 and exported then (a minimal one-line edit to `ui/app.slint` in Task 7); Task 8 only re-checks the list.

**Rust side (`src/ui.rs`):**
- `create_library(core)` wires every callback to `AppCore` setters listed in Task 5 (add/select/remove wallpaper, fit, scene, speed, blur, fps, module toggles, taskbar mode/opacity/tint/floating/border, island mode/align/offset, island cycle, profile chosen, cycle profile, engine master, reset, widget toggles/opacity, clock controls, autostart, pause_on_fullscreen, jump tab, minimize, close, toast from core).
  - Engine master button: `core.set_paused(!paused)`.
  - Minimize: `ShowWindow(hwnd, SW_MINIMIZE)`; Close: hide window (existing close-to-tray behavior; no quit).
- `refresh_library(window, core)` (called only while visible): diff-before-set for every property:
  - settings snapshot → rows, active name, status/error, fit, paused, island fields, autostart, clock fields, scene/speed/blur/fps, taskbar module/mode/opacity/tint/floating/border, island mode/align/offset, module toggles, widget toggles/opacity, profile, pause_on_fullscreen.
  - Telemetry: `core.sample_telemetry(Instant::now())` (1 Hz; RAM/proc CPU/sys CPU/NVML; chart push every 5 s while not paused) → set navbar ram/cpu/gpu, perf pill values from `EngineHandle.perf` + `sys_cpu_pct` + GPU, System cards (Memory/CPU Load), chart.
  - Widgets preview: clock text (minute), weather state, visualizer bars (`core.visualizer`), timer text (`island::countdown_text(core.island_timer_secs.load(Ordering::Relaxed))`, published by Task 6) and activity title/detail for Notice.
  - Toast: `core.toast_text(Instant::now())` → set/hide.
  - My Desktop still image: if active path changed and extension is still image, `slint::Image::load_from_path(Path::new(path)).ok()`; else clear; diff by path.
  - Chart helpers in `telemetry.rs` (pure, tested):
    - `pub fn nice_bounds(min: f64, max: f64) -> (f64, f64)` — span never zero (e.g. all-equal → `(v*0.9, v*1.1)` or `(0, max(1,v*1.1))`), rounds out to 1/2/5×10^n; non-negative.
    - `pub fn chart_geometry(samples: &[TelemetrySample], ram_bounds: (f64, f64), cpu_bounds: (f64, f64), w: f32, h: f32) -> ChartPaths` where `ChartPaths { ram_line: String, ram_fill: String, cpu_dash: String, ram_ticks: Vec<(f32, String)>, cpu_ticks: Vec<(f32, String)> }`; 12 x-slots, samples right-aligned (`slot = 12 - len + i`), x = `slot / 11 * w`; CPU dashes emitted as explicit `M x y L x2 y2` subpaths in 4-on/4-off pattern (4 px at reference, scale with chart width? fixed 4 px); y maps `value` into `[h, 0]`. Empty samples → empty strings.
    - Fixed x labels `-60s` … `-5s` (12 labels) built in Slint or Rust.
  - Chart rendering in Slint: `Path { commands: root.ram-line; stroke: rgba(226,236,248,0.85); stroke-width: 1.6px; fill: transparent }`, `Path { commands: root.ram-fill; fill: rgba(226,236,248,0.08) }`, `Path { commands: root.cpu-dash; stroke: rgba(140,168,204,0.65); stroke-width: 1.4px }`; tick labels 10 px mono (`rgba(220,232,248,0.55)` left, `rgba(140,168,204,0.55)` right), time labels 10 px mono white 38%; grid lines white 4% vertical / 5% horizontal (RAM axis only); legend 11 px Inter white 65%.

**Tests (`telemetry.rs`/`ui.rs`):**
- `nice_bounds_rounds_cleanly` — (27.8, 28.6) → clean lo/hi with lo < min and hi > max; (0.0, 0.0) → span > 0; (0, 100) → (0, 100); negatives clamped to 0.
- `chart_paths_empty_is_empty` — no samples → empty line/fill/dash.
- `chart_paths_right_aligns_samples` — 3 samples → first x at slot 9 of 12; ram_fill closes with `Z`.
- `cpu_dash_splits_line_into_segments` — a horizontal CPU line of length 40 yields `M`/`L` pairs separated by 4 px gaps (≥ 4 segments), no dash longer than 4 px.
- `tick_labels_match_bounds` — RAM tick strings end with " MB", CPU ticks with "%"; counts 4–6.
- Existing `rows_equal` behavior preserved (row diffing).

---

### Task 9: Logo, fonts, build.rs, tray icon

**Files:** `assets/logo.png` (already generated, untracked), `assets/app.ico` (already generated, untracked), `assets/fonts/Inter-{Regular,Medium,SemiBold}.ttf`, `assets/fonts/JetBrainsMono-Regular.ttf`, `assets/fonts/README.md`, `assets/app.rc`, `build.rs`, `Cargo.toml`, `src/tray.rs`, `ui/theme.slint`

**Steps:**
- Copy fonts from `C:\Users\ASUS\AppData\Local\Temp\inter-test\Inter-{Regular,Medium,SemiBold}.ttf` and `C:\Users\ASUS\AppData\Local\Temp\JetBrainsMono-Regular.ttf` into `assets/fonts/`. Add `assets/fonts/README.md` listing the four files, their families/styles, and that they are licensed under the SIL Open Font License 1.1 (include the OFL text if available locally; otherwise link https://openfontlicense.org).
- `ui/theme.slint`: add `import "../assets/fonts/Inter-Regular.ttf";`, `import "../assets/fonts/Inter-Medium.ttf";`, `import "../assets/fonts/Inter-SemiBold.ttf";`, `import "../assets/fonts/JetBrainsMono-Regular.ttf";` at the top (Slint embeds imported fonts). Use `font-family: "Inter"` with weights 400/500/600 and `"JetBrains Mono"` weight 400. If Slint's static-weight selection does not render weights distinctly, fall back to `"Segoe UI"` / `"Consolas"` per design (verify visually).
- `assets/app.rc`: `1 ICON "app.ico"`.
- `build.rs`:
  - `rerun-if-changed` for `ui/app.slint`, `ui/library.slint`, `ui/theme.slint`, `ui/components.slint`, `ui/island.slint`, `ui/clock.slint`, `ui/widgets.slint`, `assets/logo.png`, `assets/app.ico`, `assets/app.rc`, `assets/fonts/Quicksand-Bold.ttf`, and the four new fonts.
  - Compile the rc: search PATH for `windres.exe`; if found run `windres assets/app.rc -O coff -o <OUT_DIR>/app.res` (current dir = crate root), on success print `cargo:rustc-link-arg-bins=<OUT_DIR>/app.res`; on failure or missing windres print `cargo:warning=windres unavailable; using runtime tray icon` and continue (no build failure).
  - Keep `slint_build` config `with_style("fluent-dark")` and `compile_with_config("ui/app.slint", config)`.
- `Cargo.toml`: add features `"Win32_Graphics_Direct3D_Fxc"`, `"Win32_Media_Audio"`, `"Win32_Networking_WinHttp"`, `"Win32_System_Performance"` (keep existing list; add `Win32_Media_Audio_Endpoints` only if the compiler asks — it is implied by `Win32_Media_Audio`).
- `src/tray.rs`:
  - Replace `LoadIconW(None, IDI_APPLICATION)` with `load_app_icon()`: parse `include_bytes!("../assets/app.ico")` (ICONDIR 6 bytes: reserved, type=1, count; 16-byte entries: w, h, colors, reserved, planes, bitcount, bytes, offset); pick the entry with the largest `w` ≤ 48 (prefer 32 if present, else 48, else largest); call `CreateIconFromResourceEx(data_ptr, bytes, true, 0x00030000, w, h, LR_DEFAULTCOLOR)`; on any failure fall back to `LoadIconW(None, IDI_APPLICATION)`. Cache the HICON in a `OnceLock` so `TaskbarCreated` re-add uses the same handle; `DestroyIcon` on thread exit (optional).
  - Menu: use `effective_taskbar()` for check marks and call `ctx.core.set_module_taskbar(false)` when unchecking Clear/Acrylic (or `set_taskbar_mode(mode)` when checking), so module state stays authoritative. Keep existing items (Open, Pause/Resume, Hide/Show Island, Desktop clock, Transparent taskbar, Acrylic taskbar, NVIDIA overlay, Quit).
  - Tray menu calls `set_taskbar_mode(Off)` / `set_module_taskbar(false)`; both are valid after Task 5 (Off maps to module off).
- Verify: `cargo build --release` links the icon with windres present; temporarily rename `windres.exe` (or run with a PATH lacking it) to confirm the fallback build succeeds; check exe icon in Explorer and tray icon = glass-D.
- Ordering note: `build.rs` lists `ui/theme.slint`, `ui/components.slint`, `ui/widgets.slint` in `rerun-if-changed`; those files exist by the time Task 9 runs (Tasks 7–8). Do not add those lines before the files exist.

---

### Task 10: Wire main.rs lifecycle, visibility-gated polling, shutdown

**Files:** `src/main.rs`

- Module declarations: `mod telemetry; mod weather; mod widgets;`.
- Startup: `let settings = Settings::load(); taskbar::start(taskbar::Appearance::from_settings(&settings)); let engine = wallpaper::start(&settings); let core = AppCore::new(settings, engine); taskbar::set_activity_core(core.clone());` then `create_library`, `Island::new`, `Clock::new`, `Widgets::new`, `tray::spawn`; `show_library` if `!minimized`.
- 100 ms Slint timer: drain `AppEvent`; first-show center/focus; **only when `w.window().is_visible()`** call `ui::refresh_library(&w, &timer_core)`. When hidden, skip the refresh (no settings clone, telemetry, NVML, chart, weather read). Keep the existing cheap visibility check.
- Shutdown: `EngineCommand::Shutdown`; `taskbar::shutdown()` (sends Off/restore including border/floating clear); `tray.stop()`; drop `island`, `clock`, `widgets`; join engine; drop `library`; `OleUninitialize`.
- Single-instance and `--minimized` behavior unchanged.

**Verification:** single-instance reopen, tray show, close-to-tray, minimize, Explorer restart re-attach, and clean exit (no lingering tray icon/engine) still work.

---

### Task 11: Full test run, build, deploy, live verification, commit

- `cargo test --release` — all new and existing tests green.
- `cargo build --release` (with `windres` on PATH); confirm `target/release/explorer_tap.dll` and `dynamic-engine.exe` built.
- Deploy: stop the running instance, copy `dynamic-engine.exe` + `explorer_tap.dll` to `%LOCALAPPDATA%\Dynamic Engine\`, start the app.
- Live verification against the spec:
  - Six tabs, preview, profiles, toasts, logo, fonts, navbar drag, minimize/close vs `dynamic_engine.html`.
  - Each procedural scene on the real desktop: visual match, CPU/GPU readings, perf pill real fps/ms; switch to My Desktop resumes video; wallpaper module off shows Windows wallpaper.
  - Taskbar Clear/Blur/Acrylic/Opaque, opacity, 5 tints, Top Hairline, Floating Dock (inspect `%TEMP%\dynamic_engine_tap.log` for floating property writes; fallback keeps tint); Explorer restart restore; module off restores Explorer.
  - Island Idle/Timer/Notice, Left/Center/Right, offset, pill click cycle, 25:00 countdown (pauses when hidden, 00:00 end); hover expand/drop/drag/right-click unchanged.
  - Widgets: clock, real CPU/RAM counters, weather online + offline fallback, visualizer reacting to audio; overlay opacity; hidden while off; click-through on desktop.
  - System: real memory/CPU cards, live chart with separate axes and 5 s samples, Pause on Fullscreen toggle, Launch at Startup toggle, Mond clock unchanged.
  - Settings window hidden in tray → steady-state CPU near ≈0.5 %, no audio/network/telemetry polling.
- `git add` source, assets, build files, design doc, plan; commit; push to `main`.
