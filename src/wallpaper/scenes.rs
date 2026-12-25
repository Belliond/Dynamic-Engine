//! Procedural wallpaper scenes: HLSL sources, constants and timing helpers.
//!
//! All four procedural scenes (Aurora / Grid / Waves / Stars) share the same
//! fullscreen-triangle vertex shader and a 5-tap blur wrapper; only the
//! `scene_at` body differs. Formulas mirror the HTML preview canvas 1:1 in a
//! 540-px-high reference space (`ref_w = 540 * W / H`).

use crate::config::{Scene, FRAME_LIMITS};
use std::time::Duration;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SceneConstants {
    pub time: f32,
    pub blur: f32,
    pub ref_w: f32,
    pub ref_h: f32,
    pub _pad: [f32; 4],
}

/// Builds one complete HLSL source (shared VS + the scene's `scene_at` body +
/// shared blur PS wrapper). `$body` must be a string literal so `concat!` works.
macro_rules! scene_src {
    ($body:literal) => {
        concat!(
            "cbuffer Scene : register(b0) { float4 params; };\n",
            "struct VSOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };\n",
            "VSOut vs_main(uint id : SV_VertexID) {\n",
            "    float2 uv = float2((id << 1) & 2, id & 2);\n",
            "    VSOut o;\n",
            "    o.pos = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);\n",
            "    o.uv = uv;\n",
            "    return o;\n",
            "}\n",
            $body,
            "\nfloat4 ps_main(VSOut i) : SV_Target {\n",
            "    float t = params.x;\n",
            "    float blur = params.y;\n",
            "    float2 res = params.zw;\n",
            "    float2 p = i.uv * res;\n",
            "    float3 c;\n",
            "    if (blur > 0.0) {\n",
            "        float2 d = float2(blur, blur);\n",
            "        float2 d2 = float2(blur, -blur);\n",
            "        c = 0.36 * scene_at(p, t, res)\n",
            "          + 0.16 * (scene_at(p + d, t, res) + scene_at(p - d, t, res)\n",
            "                  + scene_at(p + d2, t, res) + scene_at(p - d2, t, res));\n",
            "    } else {\n",
            "        c = scene_at(p, t, res);\n",
            "    }\n",
            "    return float4(c, 1.0);\n",
            "}\n"
        )
    };
}

/// Aurora (Mist Navy): diagonal 3-stop gradient with two drifting radial orbs.
static AURORA_SRC: &str = scene_src!(
    r#"
float3 scene_at(float2 p, float t, float2 res) {
    float w = res.x;
    float h = res.y;
    // Linear gradient (0,0) -> (w,h): #040812 -> #09162B (0.55) -> #050B16.
    float g = saturate(dot(p, float2(w, h)) / (w * w + h * h));
    float3 c0 = float3(4.0, 8.0, 18.0) / 255.0;
    float3 c1 = float3(9.0, 22.0, 43.0) / 255.0;
    float3 c2 = float3(5.0, 11.0, 22.0) / 255.0;
    float3 col = g < 0.55 ? lerp(c0, c1, g / 0.55) : lerp(c1, c2, (g - 0.55) / 0.45);
    float2 o1 = float2(w * (0.28 + 0.12 * sin(t * 0.6)), h * (0.4 + 0.1 * cos(t * 0.45)));
    float k1 = saturate(length(p - o1) / (w * 0.45));
    col = lerp(col, float3(130.0, 165.0, 215.0) / 255.0, 0.16 * (1.0 - k1));
    float2 o2 = float2(w * (0.72 + 0.1 * cos(t * 0.5)), h * (0.34 + 0.12 * sin(t * 0.7)));
    float k2 = saturate(length(p - o2) / (w * 0.4));
    col = lerp(col, float3(65.0, 98.0, 150.0) / 255.0, 0.18 * (1.0 - k2));
    return col;
}
"#
);

/// Grid (Gridline): scrolling 30-px lines over #050A14 with a centre glow.
static GRID_SRC: &str = scene_src!(
    r#"
float3 scene_at(float2 p, float t, float2 res) {
    float w = res.x;
    float h = res.y;
    float3 col = float3(5.0, 10.0, 20.0) / 255.0;
    float step = 30.0;
    float off = fmod(t * 14.0, step);
    float off_y = off * 0.6;
    // Vertical lines at x = off + 30*i (i >= 0, x < w), 1 ref px wide.
    float ix = floor((p.x - off) / step + 0.5);
    float lx = off + ix * step;
    float dx = abs(p.x - lx);
    float cov_x = (ix >= 0.0 && lx < w) ? 1.0 - smoothstep(0.5, 1.0, dx) : 0.0;
    // Horizontal lines at y = off*0.6 + 30*i.
    float iy = floor((p.y - off_y) / step + 0.5);
    float ly = off_y + iy * step;
    float dy = abs(p.y - ly);
    float cov_y = (iy >= 0.0 && ly < h) ? 1.0 - smoothstep(0.5, 1.0, dy) : 0.0;
    // Stroked in order (vertical, then horizontal), matching the canvas.
    col = lerp(col, float3(1.0, 1.0, 1.0), 0.045 * cov_x);
    col = lerp(col, float3(1.0, 1.0, 1.0), 0.045 * cov_y);
    float2 c = float2(w * 0.5, h * 0.48);
    float k = saturate(length(p - c) / (w * 0.55));
    col = lerp(col, float3(180.0, 205.0, 238.0) / 255.0, 0.08 * (1.0 - k));
    return col;
}
"#
);

/// Waves (Tide): vertical gradient plus three translucent sine fills.
static WAVES_SRC: &str = scene_src!(
    r#"
float3 scene_at(float2 p, float t, float2 res) {
    float h = res.y;
    float3 col = lerp(
        float3(4.0, 8.0, 17.0) / 255.0,
        float3(12.0, 27.0, 51.0) / 255.0,
        saturate(p.y / h));
    float y0 = h * 0.60 + sin(p.x * 0.009 + t * 2.0 * 0.8) * 14.0;
    col = lerp(col, float3(165.0, 192.0, 228.0) / 255.0, 0.08 * smoothstep(y0 - 0.5, y0 + 0.5, p.y));
    float y1 = h * 0.72 + sin(p.x * 0.007 + t * 2.0 * -0.6) * 18.0;
    col = lerp(col, float3(95.0, 130.0, 180.0) / 255.0, 0.12 * smoothstep(y1 - 0.5, y1 + 0.5, p.y));
    float y2 = h * 0.84 + sin(p.x * 0.012 + t * 2.0 * 1.0) * 10.0;
    col = lerp(col, float3(205.0, 222.0, 245.0) / 255.0, 0.07 * smoothstep(y2 - 0.5, y2 + 0.5, p.y));
    return col;
}
"#
);

/// Stars (Drift): 58 drifting disks from the static b1 star table.
static STARS_SRC: &str = scene_src!(
    r#"
cbuffer Stars : register(b1) { float4 star_a[58]; float4 star_b[58]; };

float3 scene_at(float2 p, float t, float2 res) {
    float h = res.y;
    float3 col = lerp(
        float3(4.0, 7.0, 15.0) / 255.0,
        float3(9.0, 20.0, 38.0) / 255.0,
        saturate(p.y / h));
    float3 star_col = float3(224.0, 234.0, 248.0) / 255.0;
    for (int i = 0; i < 58; i++) {
        float4 a = star_a[i];
        float v = star_b[i].x;
        float2 c = float2(frac(a.x - v * 160.0 * t) * res.x, a.y * res.y);
        float r = a.z;
        float2 d = p - c;
        float rr = r + 1.0;
        if (dot(d, d) < rr * rr) {
            float cov = 1.0 - smoothstep(r - 0.5, r + 0.5, length(d));
            col = lerp(col, star_col, a.w * cov);
        }
    }
    return col;
}
"#
);

/// Solid fill used when the wallpaper module is off (mirrors the HTML's
/// `#050911` off-state); the renderer never compiles this arm.
static OFF_SRC: &str = scene_src!(
    r#"
float3 scene_at(float2 p, float t, float2 res) {
    return float3(5.0, 9.0, 17.0) / 255.0;
}
"#
);

pub fn hlsl(scene: Scene) -> &'static str {
    match scene {
        Scene::Aurora => AURORA_SRC,
        Scene::Grid => GRID_SRC,
        Scene::Waves => WAVES_SRC,
        Scene::Stars => STARS_SRC,
        Scene::Mydesktop => OFF_SRC,
    }
}

/// Deterministic 58-star table: `(x0, y0, r, a, v)`.
///
/// The HTML seeds its stars with `Math.random()`; the desktop build uses a
/// fixed 32-bit LCG (`state = state * 1664525 + 1013904223`, top 24 bits as
/// the unit float) so the scene is identical every launch.
pub fn star_table() -> [(f32, f32, f32, f32, f32); 58] {
    let mut state: u32 = 0x9E37_79B9;
    let mut next = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((state >> 8) as f32) / 16_777_216.0
    };
    let mut table = [(0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32); 58];
    for slot in &mut table {
        let x0 = next();
        let y0 = next();
        let r = 0.35 + next() * 1.4;
        // HTML object field order is x, y, r, v, a: keep the draw order 1:1.
        let v = 0.00015 + next() * 0.0005;
        let a = 0.2 + next() * 0.55;
        *slot = (x0, y0, r, a, v);
    }
    table
}

/// True only for the library-media scene (My Desktop).
pub fn scene_uses_media(scene: Scene) -> bool {
    matches!(scene, Scene::Mydesktop)
}

/// HTML advances `t += 0.01 * speed` per 60 fps frame, i.e. `0.6 * speed` per second.
pub fn advance_scene_time(t: &mut f64, dt: Duration, speed: f32) {
    *t += dt.as_secs_f64() * speed as f64 * 0.6;
}

/// Frame pacing interval for a frame limit; unknown values fall back to 60 fps.
pub fn frame_interval(fps: i32) -> Duration {
    let fps = if FRAME_LIMITS.contains(&fps) { fps } else { FRAME_LIMITS[1] };
    Duration::from_secs_f64(1.0 / fps as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::PCSTR;
    use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
    use windows::Win32::Graphics::Direct3D::{ID3DBlob, ID3DInclude};

    #[test]
    fn scene_constants_is_32_bytes() {
        assert_eq!(std::mem::size_of::<SceneConstants>(), 32);
    }

    #[test]
    fn scene_time_scale_matches_html() {
        let mut t = 0.0;
        advance_scene_time(&mut t, Duration::from_secs(1), 1.0);
        assert!((t - 0.6).abs() < 1e-9, "1s at 1.0x -> {t}");
        let mut t = 0.0;
        advance_scene_time(&mut t, Duration::from_secs(1), 2.5);
        assert!((t - 1.5).abs() < 1e-9, "1s at 2.5x -> {t}");
        let mut t = 3.25;
        advance_scene_time(&mut t, Duration::ZERO, 1.0);
        assert_eq!(t, 3.25);
    }

    #[test]
    fn frame_interval_clamps_to_limits() {
        let ms = |fps| frame_interval(fps).as_secs_f64() * 1000.0;
        assert!((ms(30) - 33.333).abs() < 0.01, "30 -> {}", ms(30));
        assert!((ms(60) - 16.667).abs() < 0.01, "60 -> {}", ms(60));
        assert!((ms(120) - 8.333).abs() < 0.01, "120 -> {}", ms(120));
        assert_eq!(frame_interval(0), frame_interval(60));
        assert_eq!(frame_interval(999), frame_interval(60));
        assert_eq!(frame_interval(-30), frame_interval(60));
        for fps in FRAME_LIMITS {
            assert!(frame_interval(fps) > Duration::ZERO);
        }
    }

    #[test]
    fn star_table_is_deterministic() {
        let table = star_table();
        assert_eq!(table.len(), 58);
        assert_eq!(
            table[0],
            (
                0.26099914f32,
                0.9107361f32,
                0.6978004f32,
                0.65890455f32,
                0.00033881378f32
            )
        );
        for (x0, y0, r, a, v) in table {
            assert!((0.0..1.0).contains(&x0), "x0 {x0}");
            assert!((0.0..1.0).contains(&y0), "y0 {y0}");
            assert!((0.35..1.75).contains(&r), "r {r}");
            assert!((0.00015..0.00065).contains(&v), "v {v}");
            assert!((0.2..0.75).contains(&a), "a {a}");
        }
        assert_eq!(star_table(), table);
    }

    #[test]
    fn only_mydesktop_uses_media() {
        assert!(scene_uses_media(Scene::Mydesktop));
        for scene in [Scene::Aurora, Scene::Grid, Scene::Waves, Scene::Stars] {
            assert!(!scene_uses_media(scene), "{scene:?}");
        }
    }

    #[test]
    fn all_scene_shaders_compile() {
        for scene in [
            Scene::Mydesktop,
            Scene::Aurora,
            Scene::Grid,
            Scene::Waves,
            Scene::Stars,
        ] {
            let src = hlsl(scene);
            assert!(src.contains("vs_main"), "{scene:?} missing VS");
            assert!(src.contains("ps_main"), "{scene:?} missing PS");
            for (entry, target) in [("vs_main", "vs_5_0"), ("ps_main", "ps_5_0")] {
                let entry_c = std::ffi::CString::new(entry).unwrap();
                let target_c = std::ffi::CString::new(target).unwrap();
                let mut blob: Option<ID3DBlob> = None;
                let mut errs: Option<ID3DBlob> = None;
                let res = unsafe {
                    D3DCompile(
                        src.as_ptr() as *const std::ffi::c_void,
                        src.len(),
                        None::<&PCSTR>,
                        None,
                        None::<&ID3DInclude>,
                        PCSTR(entry_c.as_ptr() as *const u8),
                        PCSTR(target_c.as_ptr() as *const u8),
                        D3DCOMPILE_OPTIMIZATION_LEVEL3,
                        0,
                        &mut blob as *mut Option<ID3DBlob>,
                        Some(&mut errs as *mut Option<ID3DBlob>),
                    )
                };
                if let Err(e) = res {
                    let msg = errs
                        .as_ref()
                        .map(|b| unsafe {
                            let p = b.GetBufferPointer() as *const u8;
                            String::from_utf8_lossy(std::slice::from_raw_parts(
                                p,
                                b.GetBufferSize(),
                            ))
                            .trim_end_matches('\0')
                            .to_string()
                        })
                        .unwrap_or_default();
                    panic!("{scene:?} {entry} failed: {e}\n{msg}");
                }
                assert!(blob.is_some(), "{scene:?} {entry} produced no blob");
            }
        }
    }
}
