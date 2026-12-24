//! Video decoding through Windows Media Foundation's Source Reader.
//! The GPU decodes when it can: frames arrive as NV12 D3D11 textures and never touch the
//! CPU. Software decoders still work through a CPU upload path (NV12 or RGB32 fallback).
//! Only the current frame lives in memory.

use anyhow::{anyhow, Result};
use std::time::{Duration, Instant};
use windows::core::{GUID, Interface, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;

use super::source::Frame;

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Schedules the next frame: never earlier than one interval after the previous frame,
/// and snaps to `now` when we fell more than 250 ms behind (covered window, stall).
fn schedule(base: Instant, last_due: Option<Instant>, interval: Duration, now: Instant) -> Instant {
    let mut due = base;
    if let Some(prev) = last_due {
        due = due.max(prev + interval);
    }
    if now.saturating_duration_since(due) > Duration::from_millis(250) {
        due = now;
    }
    due
}

/// Decoders pad the picture to 16-px alignment and MF hands us the padded size with no
/// aperture. The pad is literally zeroed (Y=0, chroma=0), which no real picture produces
/// (black is Y=16, chroma=128), so it shows up as a green edge. Trim it once per file.
fn content_size(y: &[u8], uv: &[u8], w: u32, h: u32, ys: u32, uvs: u32) -> (u32, u32) {
    // alignment padding never exceeds one macroblock (16 px); cap so a black frame
    // cannot eat real content
    const MAX: usize = 16;
    let (w, h, ys, uvs) = (w as usize, h as usize, ys as usize, uvs as usize);
    let chroma = |r: usize, x: usize| {
        let i = (r / 2) * uvs + (x / 2) * 2;
        i + 1 < uv.len() && uv[i] == 0 && uv[i + 1] == 0
    };
    let luma = |r: usize, x: usize| y[r * ys + x] == 0;
    let pad_col = |x: usize| (0..h).all(|r| luma(r, x) && chroma(r, x));
    let pad_row = |r: usize| (0..w).all(|x| luma(r, x) && chroma(r, x));
    let mut vw = w;
    while vw > 1 && w - vw < MAX && pad_col(vw - 1) {
        vw -= 1;
    }
    let mut vh = h;
    while vh > 1 && h - vh < MAX && pad_row(vh - 1) {
        vh -= 1;
    }
    (vw as u32, vh as u32)
}

/// Visible rectangle of a hardware-decoded picture inside its texture, from the media
/// type's display aperture (`MFVideoArea`: two `MFOffset` then two `LONG`).
fn display_aperture(mt: &IMFMediaType) -> Option<(u32, u32, u32, u32)> {
    unsafe {
        let size = mt.GetBlobSize(&MF_MT_MINIMUM_DISPLAY_APERTURE).ok()? as usize;
        if size < 16 {
            return None;
        }
        let mut blob = [0u8; 16];
        mt.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut blob, None).ok()?;
        parse_aperture(&blob)
    }
}

fn parse_aperture(blob: &[u8; 16]) -> Option<(u32, u32, u32, u32)> {
    let ox = i16::from_le_bytes([blob[2], blob[3]]);
    let oy = i16::from_le_bytes([blob[6], blob[7]]);
    let width = u32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]);
    let height = u32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]);
    (ox >= 0 && oy >= 0 && width > 0 && height > 0).then_some((ox as u32, oy as u32, width, height))
}

pub struct VideoSource {
    reader: IMFSourceReader,
    _manager: Option<IMFDXGIDeviceManager>,
    width: u32,
    height: u32,
    rgb: bool,
    bottom_up: bool,
    first_ts: Option<i64>,
    epoch: Instant,
    interval: Duration,
    last_due: Option<Instant>,
    pending: Option<(Frame, Instant)>,
    visible: Option<(u32, u32)>,
    /// Display aperture from the current media type. The media type only changes on a
    /// format switch, so it is fetched once instead of on every decoded frame.
    aperture_known: bool,
    aperture: Option<(u32, u32, u32, u32)>,
}

unsafe fn set_output(reader: &IMFSourceReader, subtype: &GUID) -> Result<()> {
    let mt = MFCreateMediaType()?;
    mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    mt.SetGUID(&MF_MT_SUBTYPE, subtype)?;
    reader.SetCurrentMediaType(STREAM, None, &mt)?;
    Ok(())
}

impl VideoSource {
    pub fn open(path: &str, device: &windows::Win32::Graphics::Direct3D11::ID3D11Device) -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| anyhow!("MFStartup failed: {e}"))?;
            let mut attrs_opt: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs_opt, 3)?;
            let attrs = attrs_opt.ok_or_else(|| anyhow!("MFCreateAttributes returned null"))?;
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 0)?;
            attrs.SetUINT32(&MF_SOURCE_READER_DISABLE_DXVA, 0)?;
            // Hardware decoding returns GPU textures; without a device manager MF falls
            // back to CPU frames, which the rest of the pipeline still handles.
            let mut reset_token = 0u32;
            let mut manager_opt: Option<IMFDXGIDeviceManager> = None;
            let mut manager = None;
            if MFCreateDXGIDeviceManager(&mut reset_token, &mut manager_opt).is_ok() {
                if let Some(m) = manager_opt {
                    if m.ResetDevice(device, reset_token).is_ok()
                        && attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &m).is_ok()
                    {
                        manager = Some(m);
                    }
                }
            }

            let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            let reader = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attrs)
                .map_err(|e| anyhow!("cannot open video (codec missing or unsupported file): {e}"))?;

            // Wallpaper video has no audio: only select the video stream so MF does
            // not set up an audio decoder/resampler that is never read.
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            let _ = reader.SetStreamSelection(STREAM, true);

            let rgb = match set_output(&reader, &MFVideoFormat_NV12) {
                Ok(()) => false,
                Err(_) => {
                    set_output(&reader, &MFVideoFormat_RGB32)
                        .map_err(|e| anyhow!("video has no NV12/RGB32 output: {e}"))?;
                    true
                }
            };

            let mt = reader.GetCurrentMediaType(STREAM)?;
            let size = mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
            let width = (size >> 32) as u32;
            let height = (size & 0xFFFF_FFFF) as u32;
            if width == 0 || height == 0 || width > 16384 || height > 16384 {
                return Err(anyhow!("unsupported video frame size {width}x{height}"));
            }
            let stride = mt.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(0) as i32;
            let bottom_up = rgb && stride < 0;
            let rate = mt.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
            let (num, den) = ((rate >> 32) as u32, (rate & 0xFFFF_FFFF) as u32);
            let interval = if num > 0 && den > 0 {
                Duration::from_secs_f64(den as f64 / num as f64)
            } else {
                Duration::from_secs_f64(1.0 / 30.0)
            };
            // No wallpaper needs more than 250 fps; this caps bogus metadata that
            // would otherwise decode frames nonstop.
            let interval = interval.max(Duration::from_millis(4));

            Ok(Self {
                reader,
                _manager: manager,
                width,
                height,
                rgb,
                bottom_up,
                first_ts: None,
                epoch: Instant::now(),
                interval,
                last_due: None,
                pending: None,
                visible: None,
                aperture_known: false,
                aperture: None,
            })
        }
    }

    /// A hardware-decoded sample keeps its picture in a D3D11 NV12 texture; hand that
    /// texture straight to the renderer instead of copying it through the CPU.
    unsafe fn gpu_frame(&mut self, sample: &IMFSample) -> Result<Option<Frame>> {
        use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
        let Ok(buffer) = sample.GetBufferByIndex(0) else {
            return Ok(None);
        };
        let Ok(buffer) = buffer.cast::<IMFDXGIBuffer>() else {
            return Ok(None);
        };
        let slice = buffer.GetSubresourceIndex()?;
        let mut raw = std::ptr::null_mut::<std::ffi::c_void>();
        buffer.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
        if raw.is_null() {
            return Ok(None);
        }
        let texture = ID3D11Texture2D::from_raw(raw);
        let mut desc = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        if !self.aperture_known {
            self.aperture_known = true;
            self.aperture = self
                .reader
                .GetCurrentMediaType(STREAM)
                .ok()
                .and_then(|mt| display_aperture(&mt));
        }
        let (x, y, width, height) = match self.aperture {
            Some(a) => a,
            None => (0, 0, desc.Width.min(self.width), desc.Height.min(self.height)),
        };
        // NV12 copies need even, in-bounds dimensions.
        let width = width.min(desc.Width.saturating_sub(x)) & !1;
        let height = height.min(desc.Height.saturating_sub(y)) & !1;
        if width < 2 || height < 2 {
            return Ok(None);
        }
        // A video processor input view can address one array slice of an NV12
        // decoder texture directly, but only when it has a single mip level.
        let array_slice = (desc.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12
            && desc.MipLevels == 1
            && slice < desc.ArraySize)
            .then_some(slice);
        Ok(Some(Frame::Gpu {
            texture,
            slice,
            x,
            y,
            width,
            height,
            tex_width: desc.Width,
            tex_height: desc.Height,
            array_slice,
        }))
    }

    unsafe fn extract_nv12(&self, buf: &IMFMediaBuffer) -> Result<Frame> {
        let w = self.width;
        let h = self.height;
        let uw = w.div_ceil(2);
        let uh = h.div_ceil(2);
        let mut y = vec![0u8; (w * h) as usize];
        let uv_row = (uw * 2) as usize;
        let mut uv = vec![0u8; uv_row * uh as usize];

        let mut done_2d = false;
        if let Ok(b2d) = buf.cast::<IMF2DBuffer>() {
            let mut scan0: *mut u8 = std::ptr::null_mut();
            let mut pitch = 0i32;
            if b2d.Lock2D(&mut scan0, &mut pitch).is_ok() {
                let stride = pitch as usize;
                if pitch > 0 && stride >= w as usize && !scan0.is_null() {
                    for row in 0..h as usize {
                        std::ptr::copy_nonoverlapping(
                            scan0.add(row * stride),
                            y.as_mut_ptr().add(row * w as usize),
                            w as usize,
                        );
                    }
                    let uv_base = scan0.add(stride * h as usize);
                    for row in 0..uh as usize {
                        std::ptr::copy_nonoverlapping(
                            uv_base.add(row * stride),
                            uv.as_mut_ptr().add(row * uv_row),
                            uv_row.min(stride),
                        );
                    }
                    done_2d = true;
                }
                let _ = b2d.Unlock2D();
            }
        }
        if !done_2d {
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            buf.Lock(&mut ptr, None, Some(&mut len))?;
            let total = len as usize;
            let y_size = (w * h) as usize;
            if total < y_size + uv.len() || ptr.is_null() {
                let _ = buf.Unlock();
                return Err(anyhow!("NV12 buffer too small ({total} bytes)"));
            }
            std::ptr::copy_nonoverlapping(ptr, y.as_mut_ptr(), y_size);
            std::ptr::copy_nonoverlapping(ptr.add(y_size), uv.as_mut_ptr(), uv.len());
            let _ = buf.Unlock();
        }
        Ok(Frame::Nv12 {
            y,
            uv,
            width: w,
            height: h,
            y_stride: w,
            uv_stride: uv_row as u32,
        })
    }

    unsafe fn extract_rgb(&self, buf: &IMFMediaBuffer) -> Result<Frame> {
        let w = self.width;
        let h = self.height;
        let row_bytes = (w * 4) as usize;
        let mut data = vec![0u8; row_bytes * h as usize];
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut ptr, None, Some(&mut len))?;
        let total = len as usize;
        if total < row_bytes * h as usize || ptr.is_null() {
            let _ = buf.Unlock();
            return Err(anyhow!("RGB buffer too small ({total} bytes)"));
        }
        let src = std::slice::from_raw_parts(ptr, total);
        for row in 0..h as usize {
            let src_row = if self.bottom_up { h as usize - 1 - row } else { row };
            let s = &src[src_row * row_bytes..(src_row + 1) * row_bytes];
            let d = &mut data[row * row_bytes..(row + 1) * row_bytes];
            for (sp, dp) in s.chunks_exact(4).zip(d.chunks_exact_mut(4)) {
                dp[0] = sp[2];
                dp[1] = sp[1];
                dp[2] = sp[0];
                dp[3] = 255;
            }
        }
        let _ = buf.Unlock();
        Ok(Frame::Rgba {
            data,
            width: w,
            height: h,
        })
    }

    fn read_frame(&mut self) -> Result<Option<(Frame, i64)>> {
        unsafe {
            // Bounded: a stalled reader must not spin the engine thread.
            for _ in 0..16 {
                let mut flags = 0u32;
                let mut ts = 0i64;
                let mut sample: Option<IMFSample> = None;
                self.reader
                    .ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))?;

                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    // loop the video: position 0, with GUID_NULL meaning 100ns units
                    let mut pos: PROPVARIANT = std::mem::zeroed();
                    {
                        let v: &mut windows::Win32::System::Com::StructuredStorage::PROPVARIANT_0_0 =
                            &mut *pos.Anonymous.Anonymous;
                        v.vt = windows::Win32::System::Variant::VT_I8;
                        v.Anonymous.hVal = 0;
                    }
                    let _ = self.reader.SetCurrentPosition(&GUID::from_u128(0), &pos);
                    self.first_ts = None;
                    self.epoch = Instant::now();
                    self.last_due = None;
                    self.pending = None;
                    return Ok(None);
                }
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    self.aperture_known = false;
                    if let Ok(mt) = self.reader.GetCurrentMediaType(STREAM) {
                        if let Ok(size) = mt.GetUINT64(&MF_MT_FRAME_SIZE) {
                            let w = (size >> 32) as u32;
                            let h = (size & 0xFFFF_FFFF) as u32;
                            if w > 0 && h > 0 {
                                self.width = w;
                                self.height = h;
                                self.visible = None;
                            }
                        }
                    }
                }
                let Some(sample) = sample else { continue };
                if !self.rgb {
                    if let Some(frame) = self.gpu_frame(&sample)? {
                        return Ok(Some((frame, ts)));
                    }
                }
                let buf = sample.ConvertToContiguousBuffer()?;
                let mut frame = if self.rgb {
                    self.extract_rgb(&buf)?
                } else {
                    self.extract_nv12(&buf)?
                };
                if self.visible.is_none() {
                    if let Frame::Nv12 { y, uv, width, height, y_stride, uv_stride } = &frame {
                        self.visible = Some(content_size(y, uv, *width, *height, *y_stride, *uv_stride));
                    }
                }
                if let (Some((vw, vh)), Frame::Nv12 { width, height, .. }) = (self.visible, &mut frame) {
                    *width = vw.max(1);
                    *height = vh.max(1);
                }
                return Ok(Some((frame, ts)));
            }
            Ok(None)
        }
    }

    /// When the next frame is due. The engine sleeps until then instead of polling
    /// the decoder. While no frame is pending, aim one interval after the last
    /// presented frame, slightly early so decoding finishes before the deadline.
    pub fn next_due(&self) -> Option<Instant> {
        if let Some((_, due)) = &self.pending {
            return Some(*due);
        }
        match self.last_due {
            Some(last) => Some(last + self.interval.saturating_sub(Duration::from_millis(2))),
            None => Some(Instant::now() + self.interval),
        }
    }

    pub fn update(&mut self) -> Option<Frame> {
        if let Some((frame, due)) = self.pending.take() {
            if Instant::now() >= due {
                self.last_due = Some(due);
                return Some(frame);
            }
            self.pending = Some((frame, due));
            return None;
        }
        match self.read_frame() {
            Ok(Some((frame, ts))) => {
                let now = Instant::now();
                let delta = match self.first_ts {
                    None => {
                        self.first_ts = Some(ts);
                        self.epoch = now;
                        0
                    }
                    Some(first) => (ts - first).max(0) as u64,
                };
                let mut due = self.epoch + Duration::from_nanos(delta.saturating_mul(100));
                // Timestamps that do not advance (or bogus ones) would play the clip at
                // full decode speed, so keep at least one frame interval between frames.
                due = schedule(due, self.last_due, self.interval, now);
                if due <= now {
                    self.last_due = Some(now);
                    Some(frame)
                } else {
                    let due = due.min(now + Duration::from_millis(500));
                    self.pending = Some((frame, due));
                    None
                }
            }
            _ => {
                // No frame available (stall or bad sample): wait one interval before
                // asking again so a stuck reader cannot spin the engine thread.
                self.last_due = Some(Instant::now());
                None
            }
        }
    }
}

impl Drop for VideoSource {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aperture_gives_the_visible_rect() {
        // MFVideoArea for a 1920x1080 picture at the texture origin
        let blob = [0, 0, 0, 0, 0, 0, 0, 0, 128, 7, 0, 0, 56, 4, 0, 0];
        assert_eq!(parse_aperture(&blob), Some((0, 0, 1920, 1080)));
        // negative offset or zero size is rejected
        assert_eq!(parse_aperture(&[0, 0, 0xff, 0xff, 0, 0, 0, 0, 128, 7, 0, 0, 56, 4, 0, 0]), None);
        assert_eq!(parse_aperture(&[0; 16]), None);
    }

    #[test]
    fn trims_zero_padded_columns_and_rows() {
        // 8x4 picture, real content 6x3, pad column/row zeroed like a decoder surface
        let (w, h) = (8usize, 4usize);
        let mut y = vec![0u8; w * h];
        let mut uv = vec![128u8; w * 2];
        for r in 0..3 {
            for x in 0..6 {
                y[r * w + x] = 100;
            }
        }
        // pad column 6..8 and pad row 3 stay zero in both planes
        for r in 0..h {
            for x in 6..w {
                y[r * w + x] = 0;
            }
        }
        for i in 6..8 {
            uv[i] = 0;
        }
        for i in 8..uv.len() {
            uv[i] = 0;
        }
        assert_eq!(content_size(&y, &uv, 8, 4, 8, 8), (6, 3));
    }

    #[test]
    fn keeps_black_content() {
        // real black is Y=16 / chroma=128 and must not be trimmed
        let y = vec![16u8; 16 * 4];
        let uv = vec![128u8; 16 * 2];
        assert_eq!(content_size(&y, &uv, 16, 4, 16, 32), (16, 4));
    }

    #[test]
    fn pacing_never_runs_faster_than_the_interval() {
        let t0 = Instant::now();
        let now = t0 + Duration::from_millis(10);
        // zero timestamp delta must still wait one frame interval
        let due = schedule(t0, Some(t0), Duration::from_millis(33), now);
        assert_eq!(due, t0 + Duration::from_millis(33));
    }

    #[test]
    fn pacing_drops_a_deep_backlog() {
        let t0 = Instant::now();
        let now = t0 + Duration::from_secs(2);
        // 2s behind: play from now instead of decoding the backlog at full speed
        let due = schedule(t0, None, Duration::from_millis(33), now);
        assert_eq!(due, now);
    }
}
