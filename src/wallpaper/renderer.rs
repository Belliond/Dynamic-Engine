//! wgpu renderer for the wallpaper window. Draws one fullscreen triangle, converting
//! RGBA (image/GIF) or NV12 (video) to the swapchain with the selected fit mode.

use crate::config::Fit;
use anyhow::{anyhow, Result};
use std::future::Future;
use std::num::NonZeroIsize;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use windows::Win32::Foundation::HWND;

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
}

const SHADER: &str = r#"
struct U {
    scale: vec2<f32>,
    video: vec2<f32>,
    screen: vec2<f32>,
    stretch: f32,
    _pad: f32,
};
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var tex0: texture_2d<f32>;
@group(0) @binding(3) var tex1: texture_2d<f32>;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VOut {
    var out: VOut;
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

fn src_uv(uv: vec2<f32>) -> vec3<f32> {
    if (u.stretch > 0.5) {
        return vec3<f32>(uv, 1.0);
    }
    let px = uv * u.screen;
    let drawn = u.video * u.scale;
    let off = (u.screen - drawn) * 0.5;
    let p = (px - off) / u.scale;
    let inside = step(0.0, p.x) * step(p.x, u.video.x) * step(0.0, p.y) * step(p.y, u.video.y);
    return vec3<f32>(p / u.video, inside);
}

@fragment
fn fs_rgba(in: VOut) -> @location(0) vec4<f32> {
    let s = src_uv(in.uv);
    let c = textureSample(tex0, samp, clamp(s.xy, vec2<f32>(0.0), vec2<f32>(1.0))).rgb;
    return vec4<f32>(c * s.z, 1.0);
}

@fragment
fn fs_nv12(in: VOut) -> @location(0) vec4<f32> {
    let s = src_uv(in.uv);
    let uv = clamp(s.xy, vec2<f32>(0.0), vec2<f32>(1.0));
    let y = textureSample(tex0, samp, uv).r;
    let c = textureSample(tex1, samp, uv).rg;
    let yy = clamp((y * 255.0 - 16.0) / 219.0, 0.0, 1.0);
    let uu = c.r - 0.5;
    let vv = c.g - 0.5;
    let rgb = vec3<f32>(
        yy + 1.402 * vv,
        yy - 0.344136 * uu - 0.714136 * vv,
        yy + 1.772 * uu,
    );
    return vec4<f32>(clamp(rgb * s.z, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct Uniforms {
    scale: [f32; 2],
    video: [f32; 2],
    screen: [f32; 2],
    stretch: f32,
    _pad: f32,
}

/// `(scale, stretch_flag)` for the shader's fit transform.
pub fn fit_uniform(fit: Fit, screen: (u32, u32), video: (u32, u32)) -> (f32, f32) {
    let sw = screen.0.max(1) as f32;
    let sh = screen.1.max(1) as f32;
    let vw = video.0.max(1) as f32;
    let vh = video.1.max(1) as f32;
    match fit {
        Fit::Fill => ((sw / vw).max(sh / vh), 0.0),
        Fit::Fit => ((sw / vw).min(sh / vh), 0.0),
        Fit::Center => (1.0, 0.0),
        Fit::Stretch => (1.0, 1.0),
    }
}

struct NoopWake;
impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
}

fn block_on<F: Future>(fut: F) -> F::Output {
    let waker = Waker::from(Arc::new(NoopWake));
    let mut cx = Context::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

enum Current {
    Rgba {
        w: u32,
        h: u32,
        texture: wgpu::Texture,
        bind_group: wgpu::BindGroup,
    },
    Nv12 {
        w: u32,
        h: u32,
        y_tex: wgpu::Texture,
        uv_tex: wgpu::Texture,
        bind_group: wgpu::BindGroup,
    },
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pipeline_rgba: wgpu::RenderPipeline,
    pipeline_nv12: wgpu::RenderPipeline,
    layout_rgba: wgpu::BindGroupLayout,
    layout_nv12: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buf: wgpu::Buffer,
    fit: Fit,
    screen: (u32, u32),
    video: (u32, u32),
    current: Option<Current>,
}

impl Renderer {
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let raw_hwnd = NonZeroIsize::new(hwnd.0 as isize).ok_or_else(|| anyhow!("null hwnd"))?;
        let mut wh = raw_window_handle::Win32WindowHandle::new(raw_hwnd);
        wh.hinstance = NonZeroIsize::new(
            unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.0 as isize },
        );
        let surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(raw_window_handle::RawDisplayHandle::Windows(
                    raw_window_handle::WindowsDisplayHandle::new(),
                )),
                raw_window_handle: raw_window_handle::RawWindowHandle::Win32(wh),
            })
        }?;

        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| anyhow!("no suitable GPU adapter: {e}"))?;

        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("dynamic-engine"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
        }))?;

        let width = width.max(1);
        let height = height.max(1);
        let mut config = surface
            .get_default_config(&adapter, width, height)
            .ok_or_else(|| anyhow!("surface not supported by adapter"))?;
        let caps = surface.get_capabilities(&adapter);
        config.format = caps
            .formats
            .iter()
            .copied()
            .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
            .unwrap_or(config.format);
        config.present_mode = wgpu::PresentMode::Fifo;
        config.desired_maximum_frame_latency = 1;
        config.width = width;
        config.height = height;
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("wallpaper-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });

        let uniform_entry = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let sampler_entry = wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let tex_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };

        let layout_rgba = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("layout-rgba"),
            entries: &[uniform_entry, sampler_entry, tex_entry(2)],
        });
        let layout_nv12 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("layout-nv12"),
            entries: &[uniform_entry, sampler_entry, tex_entry(2), tex_entry(3)],
        });

        let make_pipeline = |layout: &wgpu::BindGroupLayout, entry: &str, label: &str| {
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: config.format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipeline_rgba = make_pipeline(&layout_rgba, "fs_rgba", "pipeline-rgba");
        let pipeline_nv12 = make_pipeline(&layout_nv12, "fs_nv12", "pipeline-nv12");

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear-clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let r = Self {
            device,
            queue,
            surface,
            config,
            pipeline_rgba,
            pipeline_nv12,
            layout_rgba,
            layout_nv12,
            sampler,
            uniform_buf,
            fit: Fit::Fill,
            screen: (width, height),
            video: (width, height),
            current: None,
        };
        r.write_uniforms();
        Ok(r)
    }

    pub fn set_fit(&mut self, fit: Fit) {
        self.fit = fit;
        self.write_uniforms();
    }

    /// Drops the current frame textures; the next draw() presents black.
    pub fn clear(&mut self) {
        self.current = None;
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let width = width.max(1);
        let height = height.max(1);
        if self.screen == (width, height) {
            return;
        }
        self.screen = (width, height);
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
        self.write_uniforms();
    }

    pub fn screen_size(&self) -> (u32, u32) {
        self.screen
    }

    fn write_uniforms(&self) {
        let (scale, stretch) = fit_uniform(self.fit, self.screen, self.video);
        let u = Uniforms {
            scale: [scale, scale],
            video: [self.video.0 as f32, self.video.1 as f32],
            screen: [self.screen.0 as f32, self.screen.1 as f32],
            stretch,
            _pad: 0.0,
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(&u as *const Uniforms as *const u8, std::mem::size_of::<Uniforms>())
        };
        self.queue.write_buffer(&self.uniform_buf, 0, bytes);
    }

    fn create_tex(&self, label: &str, w: u32, h: u32, format: wgpu::TextureFormat) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: w.max(1),
                height: h.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    /// Uploads a decoded frame, recreating textures when the format or size changed.
    pub fn upload(&mut self, frame: &FrameData) {
        match frame {
            FrameData::Rgba { data, width, height } => {
                let (w, h) = (*width, *height);
                if !matches!(self.current, Some(Current::Rgba { w: cw, h: ch, .. }) if cw == w && ch == h) {
                    let texture = self.create_tex("rgba", w, h, wgpu::TextureFormat::Rgba8Unorm);
                    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                    let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("bg-rgba"),
                        layout: &self.layout_rgba,
                        entries: &[
                            wgpu::BindGroupEntry { binding: 0, resource: self.uniform_buf.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&view) },
                        ],
                    });
                    self.current = Some(Current::Rgba { w, h, texture, bind_group });
                    self.video = (w, h);
                    self.write_uniforms();
                }
                if let Some(Current::Rgba { texture, .. }) = &self.current {
                    self.queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        data,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(w * 4),
                            rows_per_image: Some(h),
                        },
                        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    );
                }
            }
            FrameData::Nv12 { y, uv, width, height, y_stride, uv_stride } => {
                let (w, h) = (*width, *height);
                let uw = w.div_ceil(2);
                let uh = h.div_ceil(2);
                if !matches!(self.current, Some(Current::Nv12 { w: cw, h: ch, .. }) if cw == w && ch == h) {
                    let y_tex = self.create_tex("y", w, h, wgpu::TextureFormat::R8Unorm);
                    let uv_tex = self.create_tex("uv", uw, uh, wgpu::TextureFormat::Rg8Unorm);
                    let vy = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
                    let vuv = uv_tex.create_view(&wgpu::TextureViewDescriptor::default());
                    let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("bg-nv12"),
                        layout: &self.layout_nv12,
                        entries: &[
                            wgpu::BindGroupEntry { binding: 0, resource: self.uniform_buf.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&vy) },
                            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&vuv) },
                        ],
                    });
                    self.current = Some(Current::Nv12 { w, h, y_tex, uv_tex, bind_group });
                    self.video = (w, h);
                    self.write_uniforms();
                }
                if let Some(Current::Nv12 { y_tex, uv_tex, .. }) = &self.current {
                    self.queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: y_tex,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        y,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(*y_stride),
                            rows_per_image: Some(h),
                        },
                        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    );
                    self.queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: uv_tex,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        uv,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(*uv_stride),
                            rows_per_image: Some(uh),
                        },
                        wgpu::Extent3d { width: uw, height: uh, depth_or_array_layers: 1 },
                    );
                }
            }
        }
    }

    /// Presents the current frame (or black if nothing was uploaded yet).
    pub fn draw(&mut self) -> Result<()> {
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => return Ok(()),
            wgpu::CurrentSurfaceTexture::Validation => return Err(anyhow!("surface validation error")),
        };
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("de") });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("wallpaper"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            match &self.current {
                Some(Current::Rgba { bind_group, .. }) => {
                    pass.set_pipeline(&self.pipeline_rgba);
                    pass.set_bind_group(0, bind_group, &[]);
                    pass.draw(0..3, 0..1);
                }
                Some(Current::Nv12 { bind_group, .. }) => {
                    pass.set_pipeline(&self.pipeline_nv12);
                    pass.set_bind_group(0, bind_group, &[]);
                    pass.draw(0..3, 0..1);
                }
                None => {}
            }
        }
        self.queue.submit(Some(enc.finish()));
        self.queue.present(frame);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_uniform_modes() {
        // portrait video (1080x1920) on a landscape screen (1920x1080)
        let screen = (1920, 1080);
        let video = (1080, 1920);
        let (fill, f) = fit_uniform(Fit::Fill, screen, video);
        assert_eq!(f, 0.0);
        assert!((fill - 1920.0f32 / 1080.0).abs() < 1e-4);
        let (fit, _) = fit_uniform(Fit::Fit, screen, video);
        assert!((fit - 1080.0f32 / 1920.0).min(1920.0 / 1080.0) < 1e-4);
        assert!((fit - 0.5625).abs() < 1e-4);
        let (stretch, flag) = fit_uniform(Fit::Stretch, screen, video);
        assert_eq!((stretch, flag), (1.0, 1.0));
        assert_eq!(fit_uniform(Fit::Center, screen, video), (1.0, 0.0));
    }
}
