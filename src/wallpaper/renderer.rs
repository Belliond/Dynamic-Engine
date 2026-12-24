//! Presents the wallpaper with D3D11. GDI cannot work here: the desktop host
//! (`Progman`) is created without a redirection surface, so only a DXGI swapchain
//! reaches the screen. The hardware video processor does the NV12 -> RGB conversion
//! and the scaling, so there is no shader and no d3dcompiler in the process.

use anyhow::{anyhow, Result};
use std::mem::ManuallyDrop;
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

use crate::config::Fit;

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
struct Stage {
    frame: (u32, u32),
    rgb: bool,
    gpu: bool,
    input: ID3D11Texture2D,
    input_view: ID3D11VideoProcessorInputView,
    processor: ID3D11VideoProcessor,
    enumerator: ID3D11VideoProcessorEnumerator,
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
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let (w, h) = (width.max(1), height.max(1));
        if (w, h) == self.screen {
            return;
        }
        self.screen = (w, h);
        self.stage = None;
        unsafe {
            if self.swap.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0)).is_err() {
                self.screen = (0, 0);
            }
        }
    }

    pub fn screen_size(&self) -> (u32, u32) {
        self.screen
    }

    /// Copies a decoded frame into the input texture, rebuilding the pipeline when
    /// the frame size changes.
    pub fn upload(&mut self, frame: &FrameData) -> Result<()> {
        let (w, h) = match frame {
            FrameData::Rgba { width, height, .. } => (*width, *height),
            FrameData::Nv12 { width, height, .. } => (*width, *height),
            FrameData::Gpu { width, height, .. } => (*width, *height),
        };
        // NV12 surfaces need even dimensions.
        let (w, h) = ((w & !1).max(2), (h & !1).max(2));
        let rgb = matches!(frame, FrameData::Rgba { .. });
        let gpu = matches!(frame, FrameData::Gpu { .. });
        if self.stage.as_ref().is_none_or(|s| s.frame != (w, h) || s.rgb != rgb || s.gpu != gpu) {
            self.stage = Some(self.build_stage((w, h), rgb, gpu)?);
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
            if let FrameData::Gpu { texture, slice, x, y, width, height } = frame {
                let src = D3D11_BOX {
                    left: *x,
                    top: *y,
                    front: 0,
                    right: *x + *width,
                    bottom: *y + *height,
                    back: 1,
                };
                self.ctx.CopySubresourceRegion(&input, 0, 0, 0, 0, *texture, *slice, Some(&src));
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

            Ok(Stage { frame, rgb, gpu, input, input_view, processor, enumerator })
        }
    }

    /// Blits the current frame into the window and presents it.
    pub fn draw(&mut self) -> Result<()> {
        unsafe {
            let Some(stage) = &self.stage else {
                let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
                let mut rtv = None;
                self.device.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
                if let Some(rtv) = rtv {
                    self.ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
                }
                self.swap.Present(1, DXGI_PRESENT(0)).ok()?;
                return Ok(());
            };
            let blit = layout(self.fit, (self.screen.0 as i32, self.screen.1 as i32), (stage.frame.0 as i32, stage.frame.1 as i32));
            let src = to_rect(blit.src);
            let dst = to_rect(blit.dst);
            self.vctx.VideoProcessorSetStreamSourceRect(&stage.processor, 0, true, Some(&src));
            self.vctx.VideoProcessorSetStreamDestRect(&stage.processor, 0, true, Some(&dst));
            self.vctx.VideoProcessorSetOutputTargetRect(&stage.processor, false, None);
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                pInputSurface: ManuallyDrop::new(Some(stage.input_view.clone())),
                ..Default::default()
            };
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let mut output_view = None;
            self.video.CreateVideoProcessorOutputView(
                &back,
                &stage.enumerator,
                &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                    },
                },
                Some(&mut output_view),
            )?;
            let output_view = output_view.ok_or_else(|| anyhow!("no video processor output view"))?;
            // ManuallyDrop keeps the C struct plain; release our clone after the blit.
            let blit = self.vctx.VideoProcessorBlt(
                &stage.processor,
                &output_view,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            blit?;
            let _ = self.swap.Present(1, DXGI_PRESENT(0));
        }
        Ok(())
    }
}

fn to_rect(r: Rect) -> RECT {
    RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }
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
}