//! Presents the wallpaper with D3D11. GDI cannot work here: the desktop host
//! (`Progman`) is created without a redirection surface, so only a DXGI swapchain
//! reaches the screen. Media uses the hardware video processor for NV12 -> RGB
//! and scaling; procedural scenes use a lazily compiled HLSL fullscreen triangle.

use anyhow::{anyhow, Result};
use std::mem::ManuallyDrop;
use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

use crate::config::{Fit, Scene};
use crate::wallpaper::scenes::{hlsl, star_table, SceneConstants};

/// Default preview tap resolution: the stage's 960x540 logical size at 100%.
pub const DEFAULT_PREVIEW_W: u32 = 960;
pub const DEFAULT_PREVIEW_H: u32 = 540;

/// One finished preview frame, already converted to RGB8 (opaque).
pub struct PreviewFrame {
    pub rgb: slint::SharedPixelBuffer<slint::Rgb8Pixel>,
}

/// Converts BGRA rows with arbitrary source pitch into tightly packed RGB8.
fn bgra_to_rgb(src: &[u8], pitch: usize, width: usize, height: usize, dst: &mut [u8]) {
    for y in 0..height {
        let row = &src[y * pitch..y * pitch + width * 4];
        let out = &mut dst[y * width * 3..(y + 1) * width * 3];
        convert_row_bgra_to_rgb(row, out);
    }
}

#[inline]
fn convert_row_bgra_to_rgb(src: &[u8], dst: &mut [u8]) {
    let n = dst.len() / 3;
    let mut i = 0;
    #[cfg(target_arch = "x86_64")]
    if n >= 4 && std::arch::is_x86_feature_detected!("ssse3") {
        i = unsafe { convert_row_bgra_to_rgb_ssse3(src, dst, n) };
    }
    while i < n {
        let p = &src[i * 4..i * 4 + 4];
        dst[i * 3] = p[2];
        dst[i * 3 + 1] = p[1];
        dst[i * 3 + 2] = p[0];
        i += 1;
    }
}

/// Four pixels per iteration: shuffle BGRA to RGB with an SSSE3 mask and store
/// 8 + 4 bytes. Returns the number of pixels written (multiple of 4).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn convert_row_bgra_to_rgb_ssse3(src: &[u8], dst: &mut [u8], n: usize) -> usize {
    use std::arch::x86_64::*;
    let mask = _mm_setr_epi8(2, 1, 0, 6, 5, 4, 10, 9, 8, 14, 13, 12, -1, -1, -1, -1);
    let blocks = n / 4;
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();
    for b in 0..blocks {
        let v = _mm_loadu_si128(sp.add(b * 16) as *const __m128i);
        let shuffled = _mm_shuffle_epi8(v, mask);
        let o = dp.add(b * 12);
        _mm_storel_epi64(o as *mut __m128i, shuffled);
        let high = _mm_cvtsi128_si32(_mm_srli_si128::<8>(shuffled)) as u32;
        (o.add(8) as *mut u32).write_unaligned(high);
    }
    blocks * 4
}

pub enum FrameData<'a> {
    Rgba {
        data: &'a [u8],
        width: u32,
        height: u32,
    },
    Nv12 {
        y: &'a [u8],
        uv: &'a [u8],
        width: u32,
        height: u32,
        y_stride: u32,
        uv_stride: u32,
    },
    Gpu {
        texture: &'a ID3D11Texture2D,
        slice: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        tex_width: u32,
        tex_height: u32,
        /// Array slice usable as a video processor input view, when the decoder
        /// texture layout allows a direct blit (mip 0, in-range slice).
        array_slice: Option<u32>,
    },
}

/// One blit: destination rectangle and the source region it samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blit {
    pub dst: Rect,
    pub src: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Layout of the source in the client area for each fit mode.
pub fn layout(fit: Fit, client: (i32, i32), video: (i32, i32)) -> Blit {
    let (cw, ch) = (client.0.max(1), client.1.max(1));
    let (vw, vh) = (video.0.max(1), video.1.max(1));
    let full_src = Rect { x: 0, y: 0, w: vw, h: vh };
    let full_dst = Rect { x: 0, y: 0, w: cw, h: ch };
    match fit {
        Fit::Stretch => Blit { dst: full_dst, src: full_src },
        Fit::Center => {
            let (w, h) = (vw.min(cw), vh.min(ch));
            Blit {
                dst: Rect { x: (cw - w) / 2, y: (ch - h) / 2, w, h },
                src: Rect { x: (vw - w) / 2, y: (vh - h) / 2, w, h },
            }
        }
        Fit::Fit => {
            // whole picture visible, letterboxed
            let scale = (cw as f32 / vw as f32).min(ch as f32 / vh as f32);
            let (w, h) = (((vw as f32 * scale) as i32).max(1), ((vh as f32 * scale) as i32).max(1));
            Blit {
                dst: Rect { x: (cw - w) / 2, y: (ch - h) / 2, w, h },
                src: full_src,
            }
        }
        Fit::Fill => {
            // covers the client, cropping the longer side
            let scale = (cw as f32 / vw as f32).max(ch as f32 / vh as f32);
            let (sw, sh) = (
                ((cw as f32 / scale) as i32).clamp(1, vw),
                ((ch as f32 / scale) as i32).clamp(1, vh),
            );
            Blit {
                dst: full_dst,
                src: Rect { x: (vw - sw) / 2, y: (vh - sh) / 2, w: sw, h: sh },
            }
        }
    }
}

/// Everything tied to one (frame size, frame format, screen size) combination.
/// Used for CPU frames and for the GPU copy fallback.
struct Stage {
    frame: (u32, u32),
    rgb: bool,
    gpu: bool,
    input: ID3D11Texture2D,
    input_view: ID3D11VideoProcessorInputView,
    processor: ID3D11VideoProcessor,
    enumerator: ID3D11VideoProcessorEnumerator,
    /// Last source/dest rects pushed to the processor, so identical frames skip
    /// redundant driver calls.
    last_src: Option<RECT>,
    last_dst: Option<RECT>,
}

/// Video processor built for a decoder texture's own size, so decoded NV12
/// surfaces are blitted straight into the back buffer with no intermediate copy.
struct DirectStage {
    tex: (u32, u32),
    processor: ID3D11VideoProcessor,
    enumerator: ID3D11VideoProcessorEnumerator,
    last_src: Option<RECT>,
    last_dst: Option<RECT>,
}

/// Offscreen 16:9 preview target plus its non-blocking readback staging
/// texture. Created lazily while the library preview is actually visible.
struct PreviewTap {
    target: ID3D11Texture2D,
    staging: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    size: (u32, u32),
    /// Cached media processor for the current input format/size. Rebuilt only
    /// when the frame format changes, never per frame.
    media: Option<PreviewMedia>,
    /// True while a staging copy has been queued but not yet read back.
    pending: bool,
}

/// Cached video processor + views for the preview media path. The processor,
/// input view and output view must all come from the same enumerator.
struct PreviewMedia {
    /// (input width, input height, rgb, gpu, stage texture ptr)
    ///
    /// For the direct decoder-texture path the last field is `None`: the
    /// processor and output view only depend on the texture size, and the input
    /// view is created per frame so the decoder pool is never held alive.
    key: (u32, u32, bool, bool, Option<usize>),
    processor: ID3D11VideoProcessor,
    enumerator: ID3D11VideoProcessorEnumerator,
    output_view: ID3D11VideoProcessorOutputView,
    /// Input view for the generic stage texture (CPU frames / GPU copy).
    stage_input: Option<ID3D11VideoProcessorInputView>,
    last_src: Option<RECT>,
    last_dst: Option<RECT>,
}

/// A decoded frame still in its decoder texture, waiting for the next draw().
#[derive(Clone)]
struct GpuSrc {
    texture: ID3D11Texture2D,
    slice: u32,
    rect: D3D11_BOX,
    offset: (u32, u32),
    size: (u32, u32),
    /// Full decoder texture size (may be padded past the visible picture).
    tex: (u32, u32),
    array_slice: Option<u32>,
}

/// Cached video processor output view for one swap chain back buffer.
struct OutputView {
    back: usize,
    enumerator: usize,
    view: ID3D11VideoProcessorOutputView,
}

/// Compiled procedural scene: fullscreen-triangle VS, scene PS, dynamic
/// 32-byte `b0` constant buffer and, for Stars, the static `b1` star table.
struct ScenePipeline {
    scene: Scene,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    stars: Option<ID3D11Buffer>,
}

pub struct Renderer {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    video: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    swap: IDXGISwapChain1,
    screen: (u32, u32),
    fit: Fit,
    stage: Option<Stage>,
    direct: Option<DirectStage>,
    gpu_src: Option<GpuSrc>,
    /// The flip model rotates back buffers, so each buffer needs its own view.
    output_views: Vec<OutputView>,
    /// False after the driver rejected a direct decoder-texture blit; the copy
    /// fallback is then used for the rest of this renderer's life.
    direct_disabled: bool,
    /// Lazily compiled procedural pipeline; `Some` iff the active scene is procedural.
    scene_pipeline: Option<ScenePipeline>,
    /// Cached render target view for the procedural path: (back buffer ptr, view).
    rtv: Option<(usize, ID3D11RenderTargetView)>,
    /// Offscreen preview target for the library stage; only allocated while
    /// the UI has asked for preview frames.
    preview_tap: Option<PreviewTap>,
    /// Requested preview resolution, set by the UI to match the stage's
    /// physical pixel size (capped at 1920x1080).
    preview_size: (u32, u32),
}

impl Renderer {
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        let (width, height) = (width.max(1), height.max(1));
        unsafe {
            let mut device = None;
            let mut ctx = None;
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )?;
            let device = device.ok_or_else(|| anyhow!("no D3D11 device"))?;
            let ctx = ctx.ok_or_else(|| anyhow!("no D3D11 context"))?;
            if let Ok(mt) = device.cast::<windows::Win32::Graphics::Direct3D10::ID3D10Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            let video: ID3D11VideoDevice = device.cast()?;
            let vctx: ID3D11VideoContext = ctx.cast()?;

            let adapter = device.cast::<IDXGIDevice>()?.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };
            let swap = factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)?;
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            Ok(Self {
                device,
                ctx,
                video,
                vctx,
                swap,
                screen: (width, height),
                fit: Fit::Fill,
                stage: None,
                direct: None,
                gpu_src: None,
                output_views: Vec::new(),
                direct_disabled: false,
                scene_pipeline: None,
                rtv: None,
                preview_tap: None,
                preview_size: (DEFAULT_PREVIEW_W, DEFAULT_PREVIEW_H),
            })
        }
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn set_fit(&mut self, fit: Fit) {
        self.fit = fit;
    }

    /// Drops the current frame; the next draw() paints the desktop black.
    pub fn clear(&mut self) {
        self.stage = None;
        self.direct = None;
        self.gpu_src = None;
        self.output_views.clear();
        self.unbind_rtv();
        // A new source gets a fresh chance at the direct path.
        self.direct_disabled = false;
        // Release cached preview views tied to the old stage texture.
        if let Some(tap) = self.preview_tap.as_mut() {
            tap.media = None;
            tap.pending = false;
        }
    }

    /// Releases the cached procedural render target view. If it was bound to
    /// the output merger, clears the binding first: a bound back buffer keeps
    /// `ResizeBuffers` from resizing the swap chain.
    fn unbind_rtv(&mut self) {
        if self.rtv.take().is_some() {
            unsafe {
                self.ctx.OMSetRenderTargets(
                    None::<&[Option<ID3D11RenderTargetView>]>,
                    None::<&ID3D11DepthStencilView>,
                );
            }
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let (w, h) = (width.max(1), height.max(1));
        if (w, h) == self.screen {
            return;
        }
        self.screen = (w, h);
        self.stage = None;
        self.direct = None;
        self.gpu_src = None;
        self.output_views.clear();
        self.unbind_rtv();
        // A new back buffer gets a fresh chance at the direct path.
        self.direct_disabled = false;
        unsafe {
            if self.swap.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0)).is_err() {
                self.screen = (0, 0);
            }
        }
    }

    pub fn screen_size(&self) -> (u32, u32) {
        self.screen
    }

    /// Switches the renderer between the media path and a procedural scene.
    /// Pipelines are compiled lazily and cached until another scene is chosen.
    pub fn set_scene(&mut self, scene: Scene) -> Result<()> {
        if scene == Scene::Mydesktop {
            self.scene_pipeline = None;
            self.clear();
            return Ok(());
        }
        if self.scene_pipeline.as_ref().is_some_and(|p| p.scene == scene) {
            return Ok(());
        }
        // Drop any previous pipeline and media stage: a failed compile must not
        // leave the old scene's pipeline active under the new scene's name, and
        // the decoder resources are no longer needed for a procedural scene.
        self.scene_pipeline = None;
        self.clear();
        unsafe {
            let src = hlsl(scene);
            let vs_blob = compile_shader(src, "vs_main", "vs_5_0")?;
            let ps_blob = compile_shader(src, "ps_main", "ps_5_0")?;
            let mut vs = None;
            self.device.CreateVertexShader(blob_bytes(&vs_blob), None, Some(&mut vs))?;
            let vs = vs.ok_or_else(|| anyhow!("no vertex shader"))?;
            let mut ps = None;
            self.device.CreatePixelShader(blob_bytes(&ps_blob), None, Some(&mut ps))?;
            let ps = ps.ok_or_else(|| anyhow!("no pixel shader"))?;
            let cb = self.create_buffer(32, D3D11_USAGE_DYNAMIC, D3D11_BIND_CONSTANT_BUFFER, D3D11_CPU_ACCESS_WRITE.0 as u32, None)?;
            let stars = if scene == Scene::Stars {
                let table = star_table();
                // b1 layout: 58 float4 A (x0,y0,r,a) followed by 58 float4 B (v,0,0,0).
                let mut data = [0.0f32; 58 * 4 * 2];
                for (i, (x0, y0, r, a, v)) in table.iter().enumerate() {
                    data[i * 4] = *x0;
                    data[i * 4 + 1] = *y0;
                    data[i * 4 + 2] = *r;
                    data[i * 4 + 3] = *a;
                    let b = (58 + i) * 4;
                    data[b] = *v;
                }
                let init = D3D11_SUBRESOURCE_DATA {
                    pSysMem: data.as_ptr() as *const std::ffi::c_void,
                    SysMemPitch: 0,
                    SysMemSlicePitch: 0,
                };
                Some(self.create_buffer(
                    (data.len() * 4) as u32,
                    D3D11_USAGE_IMMUTABLE,
                    D3D11_BIND_CONSTANT_BUFFER,
                    0,
                    Some(&init),
                )?)
            } else {
                None
            };
            self.scene_pipeline = Some(ScenePipeline { scene, vs, ps, cb, stars });
            // Drop any star table left bound from a previous Stars pipeline.
            self.ctx.PSSetConstantBuffers(1, Some(&[None]));
        }
        Ok(())
    }

    fn create_buffer(
        &self,
        bytes: u32,
        usage: D3D11_USAGE,
        bind: D3D11_BIND_FLAG,
        cpu_access: u32,
        initial: Option<&D3D11_SUBRESOURCE_DATA>,
    ) -> Result<ID3D11Buffer> {
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: bytes,
            Usage: usage,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: cpu_access,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        unsafe {
            let mut buf = None;
            self.device.CreateBuffer(
                &desc,
                initial.map(|i| i as *const D3D11_SUBRESOURCE_DATA),
                Some(&mut buf),
            )?;
            buf.ok_or_else(|| anyhow!("no constant buffer"))
        }
    }

    /// Draws the active procedural scene into the full back buffer and presents it.
    pub fn draw_scene(&mut self, c: SceneConstants) -> Result<()> {
        let Some(p) = self.scene_pipeline.as_ref() else {
            return Err(anyhow!("no scene pipeline"));
        };
        let (vs, ps, cb, stars) = (p.vs.clone(), p.ps.clone(), p.cb.clone(), p.stars.clone());
        let (w, h) = self.screen;
        unsafe {
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut map))?;
            std::ptr::copy_nonoverlapping(
                &c as *const SceneConstants as *const u8,
                map.pData as *mut u8,
                std::mem::size_of::<SceneConstants>(),
            );
            self.ctx.Unmap(&cb, 0);

            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let back_ptr = back.as_raw() as usize;
            if self.rtv.as_ref().is_none_or(|(p, _)| *p != back_ptr) {
                let mut view = None;
                self.device.CreateRenderTargetView(&back, None, Some(&mut view))?;
                let view = view.ok_or_else(|| anyhow!("no render target view"))?;
                self.rtv = Some((back_ptr, view));
            }
            let rtv = self.rtv.as_ref().unwrap().1.clone();

            self.ctx.OMSetRenderTargets(Some(&[Some(rtv)]), None);
            self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            self.ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.ctx.VSSetShader(&vs, None);
            self.ctx.PSSetShader(&ps, None);
            self.ctx.PSSetConstantBuffers(0, Some(&[Some(cb)]));
            if let Some(stars) = stars {
                self.ctx.PSSetConstantBuffers(1, Some(&[Some(stars)]));
            }
            self.ctx.Draw(3, 0);
            self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }

    /// True while a procedural scene pipeline is active (not My Desktop).
    pub fn is_procedural(&self) -> bool {
        self.scene_pipeline.is_some()
    }

    /// Releases the preview tap when the UI no longer needs frames.
    pub fn drop_preview_tap(&mut self) {
        self.preview_tap = None;
    }

    /// Changes the preview resolution; the tap is rebuilt lazily at the new size.
    pub fn set_preview_size(&mut self, width: u32, height: u32) {
        let size = (width.max(1), height.max(1));
        if size != self.preview_size {
            self.preview_size = size;
            self.preview_tap = None;
        }
    }

    /// Forgets an in-flight readback so a fresh capture can start immediately
    /// after the preview is re-enabled or the scene changes.
    pub fn reset_preview_readback(&mut self) {
        if let Some(tap) = self.preview_tap.as_mut() {
            tap.pending = false;
        }
    }

    /// True while a preview copy has been queued but not yet mapped.
    pub fn preview_pending(&self) -> bool {
        self.preview_tap.as_ref().is_some_and(|t| t.pending)
    }

    fn ensure_preview_tap(&mut self) -> Result<()> {
        if self.preview_tap.is_some() {
            return Ok(());
        }
        let (w, h) = self.preview_size;
        unsafe {
            let target = tex2d(
                &self.device,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                w,
                h,
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_RENDER_TARGET,
            )?;
            let staging = tex2d_staging(&self.device, DXGI_FORMAT_B8G8R8A8_UNORM, w, h)?;
            let mut rtv = None;
            self.device
                .CreateRenderTargetView(&target, None, Some(&mut rtv))
                .map_err(|e| anyhow!("preview rtv: {e}"))?;
            let rtv = rtv.ok_or_else(|| anyhow!("no preview rtv"))?;
            self.preview_tap = Some(PreviewTap {
                target,
                staging,
                rtv,
                size: (w, h),
                media: None,
                pending: false,
            });
        }
        Ok(())
    }

    /// Builds the cached preview media processor for one input format/size.
    /// The processor, its input view and the preview output view all come
    /// from one enumerator, as D3D11 requires.
    fn ensure_preview_media(
        &mut self,
        key: (u32, u32, bool, bool, Option<usize>),
        stage_tex: Option<&ID3D11Texture2D>,
    ) -> Result<()> {
        let tap = self.preview_tap.as_ref().unwrap();
        if tap.media.as_ref().is_some_and(|m| m.key == key) {
            return Ok(());
        }
        let (fw, fh, rgb, _gpu, _ptr) = key;
        let (ow, oh) = self.preview_tap.as_ref().unwrap().size;
        unsafe {
            let enumerator = self
                .video
                .CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputFrameRate: DXGI_RATIONAL { Numerator: 30, Denominator: 1 },
                    InputWidth: fw,
                    InputHeight: fh,
                    OutputFrameRate: DXGI_RATIONAL { Numerator: 30, Denominator: 1 },
                    OutputWidth: ow,
                    OutputHeight: oh,
                    Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                })
                .map_err(|e| anyhow!("preview enumerator: {e}"))?;
            let processor = self.video.CreateVideoProcessor(&enumerator, 0)?;
            let stream_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: if rgb { 0 } else { 1 << 4 },
            };
            self.vctx.VideoProcessorSetStreamColorSpace(&processor, 0, &stream_cs);
            self.vctx.VideoProcessorSetOutputColorSpace(
                &processor,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 },
            );
            self.vctx.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            let target = self.preview_tap.as_ref().unwrap().target.clone();
            let mut output_view = None;
            self.video
                .CreateVideoProcessorOutputView(
                    &target,
                    &enumerator,
                    &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                            Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                        },
                    },
                    Some(&mut output_view),
                )
                .map_err(|e| anyhow!("preview output view: {e}"))?;
            let output_view = output_view.ok_or_else(|| anyhow!("no preview output view"))?;
            let stage_input = match stage_tex {
                Some(tex) => {
                    let mut view = None;
                    self.video
                        .CreateVideoProcessorInputView(
                            tex,
                            &enumerator,
                            &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                                FourCC: 0,
                                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                                },
                            },
                            Some(&mut view),
                        )
                        .map_err(|e| anyhow!("preview input view: {e}"))?;
                    Some(view.ok_or_else(|| anyhow!("no preview input view"))?)
                }
                None => None,
            };
            self.preview_tap.as_mut().unwrap().media = Some(PreviewMedia {
                key,
                processor,
                enumerator,
                output_view,
                stage_input,
                last_src: None,
                last_dst: None,
            });
        }
        Ok(())
    }

    /// Blits the current media frame into the offscreen preview target and
    /// queues a copy to the staging texture. Does not consume `gpu_src`, so
    /// the desktop draw for the same frame is unaffected.
    ///
    /// Returns `Ok(true)` when a frame was queued, `Ok(false)` when there is
    /// nothing to capture yet (or the previous readback is still in flight).
    pub fn capture_media_preview(&mut self) -> Result<bool> {
        if self.preview_tap.as_ref().is_some_and(|t| t.pending) {
            return Ok(false);
        }
        if self.stage.is_none() && self.gpu_src.is_none() {
            return Ok(false);
        }
        self.ensure_preview_tap()?;
        // The blit only writes its destination rect (Fit/Center letterbox), so
        // clear the target first to avoid leaving stale pixels around it.
        let rtv = self.preview_tap.as_ref().unwrap().rtv.clone();
        unsafe {
            self.ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
        }
        // Gather everything needed before the mutable calls below so no
        // borrow of `self` crosses them.
        enum Input {
            Direct {
                texture: ID3D11Texture2D,
                slice: u32,
                size: (u32, u32),
                tex: (u32, u32),
                offset: (u32, u32),
            },
            Stage {
                input_view: ID3D11VideoProcessorInputView,
                frame: (u32, u32),
                rgb: bool,
                gpu: bool,
                tex_ptr: usize,
            },
        }
        let input = if let Some(gpu) = self.gpu_src.as_ref() {
            if let Some(slice) = gpu.array_slice.filter(|_| self.direct.is_some()) {
                Input::Direct {
                    texture: gpu.texture.clone(),
                    slice,
                    size: gpu.size,
                    tex: gpu.tex,
                    offset: gpu.offset,
                }
            } else if let Some(stage) = self.stage.as_ref() {
                Input::Stage {
                    input_view: stage.input_view.clone(),
                    frame: stage.frame,
                    rgb: stage.rgb,
                    gpu: stage.gpu,
                    tex_ptr: stage.input.as_raw() as usize,
                }
            } else {
                return Ok(false);
            }
        } else if let Some(stage) = self.stage.as_ref() {
            Input::Stage {
                input_view: stage.input_view.clone(),
                frame: stage.frame,
                rgb: stage.rgb,
                gpu: stage.gpu,
                tex_ptr: stage.input.as_raw() as usize,
            }
        } else {
            return Ok(false);
        };
        match input {
            Input::Direct { texture, slice, size, tex, offset } => {
                // Key on the full decoder texture size: the processor's input
                // rect is in texture coordinates. The input view is created
                // per frame so a decoder pool texture is never kept alive.
                let key = (tex.0, tex.1, false, true, None);
                self.ensure_preview_media(key, None)?;
                let media = self.preview_tap.as_ref().unwrap().media.as_ref().unwrap();
                let processor = media.processor.clone();
                let enumerator = media.enumerator.clone();
                let output_view = media.output_view.clone();
                let input_view = self.direct_input_view(&texture, slice, &enumerator)?;
                let (ow, oh) = self.preview_tap.as_ref().unwrap().size;
                let blit = layout(
                    self.fit,
                    (ow as i32, oh as i32),
                    (size.0 as i32, size.1 as i32),
                );
                let src = RECT {
                    left: offset.0 as i32 + blit.src.x,
                    top: offset.1 as i32 + blit.src.y,
                    right: offset.0 as i32 + blit.src.x + blit.src.w,
                    bottom: offset.1 as i32 + blit.src.y + blit.src.h,
                };
                let dst = to_rect(blit.dst);
                unsafe {
                    self.set_preview_rects(&processor, src, dst);
                    let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                        Enable: true.into(),
                        OutputIndex: 0,
                        InputFrameOrField: 0,
                        pInputSurface: ManuallyDrop::new(Some(input_view)),
                        ..Default::default()
                    };
                    let result = self.vctx.VideoProcessorBlt(
                        &processor,
                        &output_view,
                        0,
                        std::slice::from_ref(&stream),
                    );
                    ManuallyDrop::drop(&mut stream.pInputSurface);
                    result?;
                    self.copy_preview_to_staging();
                }
                Ok(true)
            }
            Input::Stage { input_view, frame, rgb, gpu, tex_ptr } => {
                let key = (frame.0, frame.1, rgb, gpu, Some(tex_ptr));
                let stage_tex = self.stage.as_ref().map(|s| s.input.clone());
                let view_matches = self
                    .preview_tap
                    .as_ref()
                    .and_then(|t| t.media.as_ref())
                    .is_some_and(|m| m.key == key);
                if !view_matches {
                    self.ensure_preview_media(key, stage_tex.as_ref())?;
                }
                let media = self.preview_tap.as_ref().unwrap().media.as_ref().unwrap();
                let processor = media.processor.clone();
                let output_view = media.output_view.clone();
                let input_view = media.stage_input.clone().unwrap_or(input_view);
                let (ow, oh) = self.preview_tap.as_ref().unwrap().size;
                let blit = layout(
                    self.fit,
                    (ow as i32, oh as i32),
                    (frame.0 as i32, frame.1 as i32),
                );
                let src = to_rect(blit.src);
                let dst = to_rect(blit.dst);
                unsafe {
                    self.set_preview_rects(&processor, src, dst);
                    let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                        Enable: true.into(),
                        OutputIndex: 0,
                        InputFrameOrField: 0,
                        pInputSurface: ManuallyDrop::new(Some(input_view)),
                        ..Default::default()
                    };
                    let result = self.vctx.VideoProcessorBlt(
                        &processor,
                        &output_view,
                        0,
                        std::slice::from_ref(&stream),
                    );
                    ManuallyDrop::drop(&mut stream.pInputSurface);
                    result?;
                    self.copy_preview_to_staging();
                }
                Ok(true)
            }
        }
    }

    unsafe fn set_preview_rects(
        &mut self,
        processor: &ID3D11VideoProcessor,
        src: RECT,
        dst: RECT,
    ) {
        let Some(media) = self.preview_tap.as_mut().and_then(|t| t.media.as_mut()) else {
            return;
        };
        if media.last_src != Some(src) {
            self.vctx
                .VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&src));
            media.last_src = Some(src);
        }
        if media.last_dst != Some(dst) {
            self.vctx
                .VideoProcessorSetStreamDestRect(processor, 0, true, Some(&dst));
            media.last_dst = Some(dst);
        }
    }

    /// Renders the active procedural scene into the offscreen preview target.
    /// Uses its own shader bindings and restores the desktop RTV cache after.
    pub fn capture_scene_preview(&mut self, c: SceneConstants) -> Result<bool> {
        if self.preview_tap.as_ref().is_some_and(|t| t.pending) {
            return Ok(false);
        }
        self.ensure_preview_tap()?;
        let Some(p) = self.scene_pipeline.as_ref() else {
            return Err(anyhow!("no scene pipeline"));
        };
        let (vs, ps, cb, stars) = (p.vs.clone(), p.ps.clone(), p.cb.clone(), p.stars.clone());
        let rtv = self.preview_tap.as_ref().unwrap().rtv.clone();
        let (ow, oh) = self.preview_tap.as_ref().unwrap().size;
        unsafe {
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut map))?;
            std::ptr::copy_nonoverlapping(
                &c as *const SceneConstants as *const u8,
                map.pData as *mut u8,
                std::mem::size_of::<SceneConstants>(),
            );
            self.ctx.Unmap(&cb, 0);
            self.ctx.OMSetRenderTargets(Some(&[Some(rtv)]), None);
            self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: ow as f32,
                Height: oh as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            self.ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.ctx.VSSetShader(&vs, None);
            self.ctx.PSSetShader(&ps, None);
            self.ctx.PSSetConstantBuffers(0, Some(&[Some(cb)]));
            if let Some(stars) = stars {
                self.ctx.PSSetConstantBuffers(1, Some(&[Some(stars)]));
            }
            self.ctx.Draw(3, 0);
            // The next desktop draw_scene() binds its own cached back-buffer
            // RTV, so the cache stays valid; just drop our preview binding.
            self.ctx.OMSetRenderTargets(None::<&[Option<ID3D11RenderTargetView>]>, None);
            self.copy_preview_to_staging();
        }
        Ok(true)
    }

    /// Queues the preview target -> staging copy unless a readback is already
    /// pending. The map in `take_preview` clears `pending`.
    unsafe fn copy_preview_to_staging(&mut self) {
        let Some(tap) = self.preview_tap.as_mut() else {
            return;
        };
        if tap.pending {
            return;
        }
        self.ctx.CopyResource(&tap.staging, &tap.target);
        tap.pending = true;
    }

    /// Non-blocking readback of the newest staged preview frame as RGB8.
    /// Returns `None` while the GPU has not finished the copy, so the caller
    /// keeps the previous image without stalling the engine thread.
    pub fn take_preview(&mut self) -> Option<slint::SharedPixelBuffer<slint::Rgb8Pixel>> {
        let tap = self.preview_tap.as_mut()?;
        if !tap.pending {
            return None;
        }
        let (w, h) = tap.size;
        unsafe {
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            let res = self.ctx.Map(
                &tap.staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut map),
            );
            if res.is_err() {
                return None;
            }
            let pitch = map.RowPitch as usize;
            let src = std::slice::from_raw_parts(map.pData as *const u8, pitch * h as usize);
            let mut buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(w, h);
            bgra_to_rgb(src, pitch, w as usize, h as usize, buf.make_mut_bytes());
            self.ctx.Unmap(&tap.staging, 0);
            tap.pending = false;
            Some(buf)
        }
    }

    /// Uploads a decoded frame, rebuilding the pipeline when the frame size changes.
    pub fn upload(&mut self, frame: &FrameData) -> Result<()> {
        if let FrameData::Gpu { texture, slice, x, y, width, height, tex_width, tex_height, array_slice } = frame {
            let gpu = GpuSrc {
                texture: (*texture).clone(),
                slice: *slice,
                rect: D3D11_BOX {
                    left: *x,
                    top: *y,
                    front: 0,
                    right: *x + *width,
                    bottom: *y + *height,
                    back: 1,
                },
                offset: (*x, *y),
                size: (*width, *height),
                tex: (*tex_width, *tex_height),
                array_slice: *array_slice,
            };
            if !self.direct_disabled {
                if self.direct.as_ref().is_none_or(|d| d.tex != (*tex_width, *tex_height)) {
                    self.direct = self.build_direct((*tex_width, *tex_height)).ok();
                    self.output_views.clear();
                }
                if self.direct.is_some() && array_slice.is_some() {
                    // Keep the decoder texture until draw() blits it, then release
                    // it so the decoder can reuse the surface from its pool.
                    self.gpu_src = Some(gpu);
                    return Ok(());
                }
                if self.direct.is_none() {
                    // Driver rejected a video processor for this texture size.
                    self.direct_disabled = true;
                }
            }
            // Fallback: copy into our own NV12 texture now, so the decoder
            // surface is released immediately.
            self.copy_gpu(&gpu)?;
            return Ok(());
        }
        self.gpu_src = None;
        let (w, h) = match frame {
            FrameData::Rgba { width, height, .. } => (*width, *height),
            FrameData::Nv12 { width, height, .. } => (*width, *height),
            FrameData::Gpu { .. } => unreachable!(),
        };
        // NV12 surfaces need even dimensions.
        let (w, h) = ((w & !1).max(2), (h & !1).max(2));
        let rgb = matches!(frame, FrameData::Rgba { .. });
        if self.stage.as_ref().is_none_or(|s| s.frame != (w, h) || s.rgb != rgb || s.gpu) {
            self.stage = Some(self.build_stage((w, h), rgb, false)?);
            self.output_views.clear();
        }
        let input = self.stage.as_ref().unwrap().input.clone();
        unsafe {
            if let FrameData::Rgba { data, .. } = frame {
                // The video processor only takes an RGB input view on a render-target
                // texture, and those cannot be mapped, so stage the swap in memory.
                let (w, h) = (w as usize, h as usize);
                let mut bgra = Vec::with_capacity(w * h * 4);
                for px in data.chunks_exact(4) {
                    bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
                self.ctx.UpdateSubresource(&input, 0, None, bgra.as_ptr() as *const _, (w * 4) as u32, 0);
                return Ok(());
            }
            let FrameData::Nv12 { y, uv, y_stride, uv_stride, .. } = frame else {
                unreachable!()
            };
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&input, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut map))?;
            let pitch = map.RowPitch as usize;
            let base = map.pData as *mut u8;
            let w = w as usize;
            let h = h as usize;
            let y_len = pitch * h;
            let plane = std::slice::from_raw_parts_mut(base, y_len + pitch * h.div_ceil(2));
            for row in 0..h {
                let src = row * *y_stride as usize;
                plane[row * pitch..row * pitch + w].copy_from_slice(&y[src..src + w]);
            }
            for row in 0..h.div_ceil(2) {
                let src = row * *uv_stride as usize;
                let dst = y_len + row * pitch;
                plane[dst..dst + w].copy_from_slice(&uv[src..src + w]);
            }
            self.ctx.Unmap(&input, 0);
        }
        Ok(())
    }

    /// Copy-path fallback for GPU frames: copies the visible crop into our own
    /// NV12 texture and rebuilds the generic stage when needed.
    fn copy_gpu(&mut self, gpu: &GpuSrc) -> Result<()> {
        let (w, h) = ((gpu.size.0 & !1).max(2), (gpu.size.1 & !1).max(2));
        if self.stage.as_ref().is_none_or(|s| s.frame != (w, h) || s.rgb || !s.gpu) {
            self.stage = Some(self.build_stage((w, h), false, true)?);
            self.output_views.clear();
        }
        let input = self.stage.as_ref().unwrap().input.clone();
        unsafe {
            self.ctx.CopySubresourceRegion(&input, 0, 0, 0, 0, &gpu.texture, gpu.slice, Some(&gpu.rect));
        }
        Ok(())
    }

    /// Builds a video processor sized for the decoder texture itself.
    fn build_direct(&self, tex: (u32, u32)) -> Result<DirectStage> {
        let (tw, th) = tex;
        let (sw, sh) = self.screen;
        unsafe {
            let num = 30;
            let rate = DXGI_RATIONAL { Numerator: num, Denominator: 1 };
            let enumerator = self.video.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: tw,
                InputHeight: th,
                OutputFrameRate: rate,
                OutputWidth: sw,
                OutputHeight: sh,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            }).map_err(|e| anyhow!("direct enumerator: {e}"))?;
            let processor = self.video.CreateVideoProcessor(&enumerator, 0).map_err(|e| anyhow!("direct processor: {e}"))?;
            let stream_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 4 };
            self.vctx.VideoProcessorSetStreamColorSpace(&processor, 0, &stream_cs);
            let output_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            self.vctx.VideoProcessorSetOutputColorSpace(&processor, &output_cs);
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 },
                },
            };
            self.vctx.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
            self.vctx.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            self.vctx.VideoProcessorSetOutputTargetRect(&processor, false, None);
            Ok(DirectStage { tex, processor, enumerator, last_src: None, last_dst: None })
        }
    }

    fn build_stage(&self, frame: (u32, u32), rgb: bool, gpu: bool) -> Result<Stage> {
        let (fw, fh) = frame;
        let (sw, sh) = self.screen;
        unsafe {
            let rate = DXGI_RATIONAL { Numerator: 30, Denominator: 1 };
            let enumerator = self.video.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: fw,
                InputHeight: fh,
                OutputFrameRate: rate,
                OutputWidth: sw,
                OutputHeight: sh,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            }).map_err(|e| anyhow!("enumerator: {e}"))?;
            let processor = self.video.CreateVideoProcessor(&enumerator, 0).map_err(|e| anyhow!("processor: {e}"))?;
            let input = if rgb {
                tex2d(&self.device, DXGI_FORMAT_B8G8R8A8_UNORM, fw, fh, D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET)?
            } else if gpu {
                tex2d(&self.device, DXGI_FORMAT_NV12, fw, fh, D3D11_USAGE_DEFAULT, D3D11_BIND_DECODER)?
            } else {
                tex2d(&self.device, DXGI_FORMAT_NV12, fw, fh, D3D11_USAGE_DYNAMIC, D3D11_BIND_DECODER)?
            };
            let mut input_view = None;
            self.video.CreateVideoProcessorInputView(
                &input,
                &enumerator,
                &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                    },
                },
                Some(&mut input_view),
            ).map_err(|e| anyhow!("input view: {e}"))?;
            let input_view = input_view.ok_or_else(|| anyhow!("no video processor input view"))?;

            // BT.601 limited-range input (what decoders emit), full-range RGB output.
            let stream_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: if rgb { 0 } else { 1 << 4 } };
            self.vctx.VideoProcessorSetStreamColorSpace(&processor, 0, &stream_cs);
            let output_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            self.vctx.VideoProcessorSetOutputColorSpace(&processor, &output_cs);
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 },
                },
            };
            self.vctx.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
            self.vctx.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            self.vctx.VideoProcessorSetOutputTargetRect(&processor, false, None);

            Ok(Stage {
                frame,
                rgb,
                gpu,
                input,
                input_view,
                processor,
                enumerator,
                last_src: None,
                last_dst: None,
            })
        }
    }

    /// Blits the current frame into the window and presents it.
    pub fn draw(&mut self) -> Result<()> {
        let Some(gpu) = self.gpu_src.take() else {
            // Direct video: a redraw without a new frame (fit change, fullscreen
            // return) has nothing to blit. Keep the frame already on screen
            // instead of clearing the back buffer to black for one tick.
            if self.direct.is_some() && self.stage.is_none() {
                return Ok(());
            }
            return self.draw_stage();
        };
        if !self.direct_disabled && self.direct.is_some() && gpu.array_slice.is_some() {
            if self.blit_direct(&gpu).is_ok() {
                return Ok(());
            }
            // Driver rejected the decoder texture as a video processor input:
            // fall back to copying it into our own texture.
            self.direct_disabled = true;
            self.direct = None;
        }
        self.copy_gpu(&gpu)?;
        self.draw_stage()
    }

    /// Direct blit: decoder texture -> video processor -> back buffer, no copy.
    fn blit_direct(&mut self, gpu: &GpuSrc) -> Result<()> {
        let slice = gpu.array_slice.ok_or_else(|| anyhow!("no direct input slice"))?;
        let (processor, enumerator) = {
            let direct = self.direct.as_ref().unwrap();
            (direct.processor.clone(), direct.enumerator.clone())
        };
        unsafe {
            let input_view = self.direct_input_view(&gpu.texture, slice, &enumerator)?;
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let output_view = self.output_view_for(&back, &enumerator)?;
            let blit = layout(
                self.fit,
                (self.screen.0 as i32, self.screen.1 as i32),
                (gpu.size.0 as i32, gpu.size.1 as i32),
            );
            // Source rect is in the decoder texture's coordinates: the fit crop
            // inside the visible picture, shifted by the display aperture origin.
            let src = RECT {
                left: gpu.offset.0 as i32 + blit.src.x,
                top: gpu.offset.1 as i32 + blit.src.y,
                right: gpu.offset.0 as i32 + blit.src.x + blit.src.w,
                bottom: gpu.offset.1 as i32 + blit.src.y + blit.src.h,
            };
            let dst = to_rect(blit.dst);
            {
                let direct = self.direct.as_mut().unwrap();
                if direct.last_src != Some(src) {
                    self.vctx.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src));
                    direct.last_src = Some(src);
                }
                if direct.last_dst != Some(dst) {
                    self.vctx.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst));
                    direct.last_dst = Some(dst);
                }
            }
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                pInputSurface: ManuallyDrop::new(Some(input_view)),
                ..Default::default()
            };
            let result = self.vctx.VideoProcessorBlt(
                &processor,
                &output_view,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result?;
            let _ = self.swap.Present(1, DXGI_PRESENT(0));
        }
        Ok(())
    }

    /// Generic path: our own input texture (CPU frames or GPU copy fallback).
    fn draw_stage(&mut self) -> Result<()> {
        unsafe {
            let Some(stage) = self.stage.as_ref() else {
                let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
                let mut rtv = None;
                self.device.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
                if let Some(rtv) = rtv {
                    self.ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
                }
                self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
                return Ok(());
            };
            let (processor, enumerator, input_view, frame) = (
                stage.processor.clone(),
                stage.enumerator.clone(),
                stage.input_view.clone(),
                stage.frame,
            );
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let output_view = self.output_view_for(&back, &enumerator)?;
            let blit = layout(
                self.fit,
                (self.screen.0 as i32, self.screen.1 as i32),
                (frame.0 as i32, frame.1 as i32),
            );
            let src = to_rect(blit.src);
            let dst = to_rect(blit.dst);
            {
                let stage = self.stage.as_mut().unwrap();
                // Only touch the processor's stream rects when they actually change.
                if stage.last_src != Some(src) {
                    self.vctx.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src));
                    stage.last_src = Some(src);
                }
                if stage.last_dst != Some(dst) {
                    self.vctx.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst));
                    stage.last_dst = Some(dst);
                }
            }
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                pInputSurface: ManuallyDrop::new(Some(input_view)),
                ..Default::default()
            };
            let result = self.vctx.VideoProcessorBlt(
                &processor,
                &output_view,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result?;
            let _ = self.swap.Present(1, DXGI_PRESENT(0));
        }
        Ok(())
    }

    /// Input view on a decoder texture/slice. Created per frame so the view never
    /// keeps a decoder pool texture alive.
    fn direct_input_view(
        &mut self,
        texture: &ID3D11Texture2D,
        slice: u32,
        enumerator: &ID3D11VideoProcessorEnumerator,
    ) -> Result<ID3D11VideoProcessorInputView> {
        unsafe {
            let mut view = None;
            self.video.CreateVideoProcessorInputView(
                texture,
                enumerator,
                &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: slice },
                    },
                },
                Some(&mut view),
            )?;
            view.ok_or_else(|| anyhow!("no direct input view"))
        }
    }

    /// Output view for the current back buffer, cached per buffer. The flip model
    /// rotates between back buffers, so both need their own cached view.
    fn output_view_for(
        &mut self,
        back: &ID3D11Texture2D,
        enumerator: &ID3D11VideoProcessorEnumerator,
    ) -> Result<ID3D11VideoProcessorOutputView> {
        let back_ptr = back.as_raw() as usize;
        let enum_ptr = enumerator.as_raw() as usize;
        if let Some(v) = self
            .output_views
            .iter()
            .find(|v| v.back == back_ptr && v.enumerator == enum_ptr)
        {
            return Ok(v.view.clone());
        }
        unsafe {
            let mut view = None;
            self.video.CreateVideoProcessorOutputView(
                back,
                enumerator,
                &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                    },
                },
                Some(&mut view),
            )?;
            let view = view.ok_or_else(|| anyhow!("no video processor output view"))?;
            self.output_views.push(OutputView {
                back: back_ptr,
                enumerator: enum_ptr,
                view: view.clone(),
            });
            Ok(view)
        }
    }
}

fn to_rect(r: Rect) -> RECT {
    RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }
}

/// Compiles one shader entry from `src` and returns its bytecode blob.
fn compile_shader(src: &str, entry: &str, target: &str) -> Result<ID3DBlob> {
    let entry_c = std::ffi::CString::new(entry)?;
    let target_c = std::ffi::CString::new(target)?;
    let mut blob: Option<ID3DBlob> = None;
    let mut errs: Option<ID3DBlob> = None;
    unsafe {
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
        .map_err(|e| {
            let detail = errs.as_ref().map(blob_text).unwrap_or_default();
            if detail.is_empty() {
                anyhow!("{target} {entry}: {e}")
            } else {
                anyhow!("{target} {entry}: {e}\n{detail}")
            }
        })?;
    }
    blob.ok_or_else(|| anyhow!("{target} {entry}: compiler returned no bytecode"))
}

fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()) }
}

fn blob_text(blob: &ID3DBlob) -> String {
    let bytes = blob_bytes(blob);
    String::from_utf8_lossy(bytes).trim_end_matches('\0').trim().to_string()
}

/// Staging texture for GPU -> CPU readback (no bind flags, CPU read access).
unsafe fn tex2d_staging(
    device: &ID3D11Device,
    format: DXGI_FORMAT,
    w: u32,
    h: u32,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut tex = None;
    device
        .CreateTexture2D(&desc, None, Some(&mut tex))
        .map_err(|e| anyhow!("staging texture {w}x{h}: {e}"))?;
    tex.ok_or_else(|| anyhow!("no staging texture"))
}

unsafe fn tex2d(
    device: &ID3D11Device,
    format: DXGI_FORMAT,
    w: u32,
    h: u32,
    usage: D3D11_USAGE,
    bind: D3D11_BIND_FLAG,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind.0 as u32,
        CPUAccessFlags: if usage == D3D11_USAGE_DYNAMIC { D3D11_CPU_ACCESS_WRITE.0 as u32 } else { 0 },
        MiscFlags: 0,
    };
    let mut tex = None;
    device.CreateTexture2D(&desc, None, Some(&mut tex)).map_err(|e| anyhow!("texture {w}x{h} fmt={} bind={}: {e}", format.0, bind.0))?;
    tex.ok_or_else(|| anyhow!("no texture"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_crops_the_long_side() {
        // portrait video on a landscape client: crop top and bottom, fill the width
        let b = layout(Fit::Fill, (1920, 1080), (1080, 1920));
        assert_eq!(b.dst, Rect { x: 0, y: 0, w: 1920, h: 1080 });
        assert_eq!(b.src.w, 1080);
        assert_eq!(b.src.h, 1080 * 1080 / 1920);
        assert_eq!(b.src.y, (1920 - b.src.h) / 2);
    }

    #[test]
    fn fit_letterboxes_and_centers() {
        let b = layout(Fit::Fit, (1920, 1080), (1080, 1920));
        assert_eq!(b.src, Rect { x: 0, y: 0, w: 1080, h: 1920 });
        assert_eq!(b.dst.h, 1080);
        assert_eq!(b.dst.w, 1080 * 1080 / 1920);
        assert_eq!(b.dst.x, (1920 - b.dst.w) / 2);
    }

    #[test]
    fn center_keeps_native_size() {
        let b = layout(Fit::Center, (1920, 1080), (1080, 1920));
        assert_eq!((b.dst.w, b.dst.h), (1080, 1080));
        assert_eq!((b.src.w, b.src.h), (1080, 1080));
    }

    #[test]
    fn bgra_rows_convert_to_rgb_with_padded_pitch_and_tail() {
        // Odd width covers the scalar tail; padding covers RowPitch > width*4.
        for width in [1usize, 3, 4, 5, 8, 13] {
            let height = 3usize;
            let pitch = width * 4 + 12;
            let mut src = vec![0u8; pitch * height];
            for y in 0..height {
                for x in 0..width {
                    let o = y * pitch + x * 4;
                    src[o] = (x * 7 + y) as u8; // B
                    src[o + 1] = (x * 3 + y * 5) as u8; // G
                    src[o + 2] = (x + y * 11) as u8; // R
                    src[o + 3] = 255;
                }
            }
            let mut dst = vec![0u8; width * height * 3];
            bgra_to_rgb(&src, pitch, width, height, &mut dst);
            for y in 0..height {
                for x in 0..width {
                    let o = y * width * 3 + x * 3;
                    let s = y * pitch + x * 4;
                    assert_eq!(&dst[o..o + 3], &[src[s + 2], src[s + 1], src[s]], "w={width} x={x} y={y}");
                }
            }
        }
    }
}