//! Streaming GIF decoder. Keeps the compressed file bytes and one composited canvas,
//! never the full list of decoded frames.

use anyhow::{anyhow, Result};
use std::io::Cursor;
use std::time::{Duration, Instant};

use super::source::Frame;

struct FrameInfo {
    buffer: Vec<u8>,
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    delay_cs: u16,
    dispose: gif::DisposalMethod,
}

struct PrevFrame {
    rect: (u32, u32, u32, u32),
    dispose: gif::DisposalMethod,
    backup: Option<Vec<u8>>,
}

pub struct GifSource {
    bytes: Vec<u8>,
    decoder: gif::Decoder<Cursor<Vec<u8>>>,
    canvas: Vec<u8>,
    width: u32,
    height: u32,
    prev: Option<PrevFrame>,
    next_due: Instant,
}

fn make_decoder(bytes: &[u8]) -> Result<(gif::Decoder<Cursor<Vec<u8>>>, u32, u32)> {
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    let decoder = opts
        .read_info(Cursor::new(bytes.to_vec()))
        .map_err(|e| anyhow!("gif decode failed: {e}"))?;
    let w = decoder.width() as u32;
    let h = decoder.height() as u32;
    Ok((decoder, w, h))
}

impl GifSource {
    pub fn open(path: &str) -> Result<Self> {
        let bytes = std::fs::read(path).map_err(|e| anyhow!("cannot read gif: {e}"))?;
        let (decoder, width, height) = make_decoder(&bytes)?;
        if width == 0 || height == 0 || width > 8192 || height > 8192 {
            return Err(anyhow!("unsupported gif size {width}x{height}"));
        }
        Ok(Self {
            bytes,
            decoder,
            canvas: vec![0u8; (width * height * 4) as usize],
            width,
            height,
            prev: None,
            next_due: Instant::now(),
        })
    }

    fn restart(&mut self) {
        if let Ok((decoder, _, _)) = make_decoder(&self.bytes) {
            self.decoder = decoder;
        }
        self.canvas.fill(0);
        self.prev = None;
    }

    fn read_one(&mut self) -> Option<FrameInfo> {
        match self.decoder.read_next_frame() {
            Ok(Some(f)) => Some(FrameInfo {
                buffer: f.buffer.to_vec(),
                left: f.left as u32,
                top: f.top as u32,
                width: f.width as u32,
                height: f.height as u32,
                delay_cs: f.delay,
                dispose: f.dispose,
            }),
            _ => None,
        }
    }

    fn dispose_prev(&mut self) {
        let Some(prev) = self.prev.take() else { return };
        let (l, t, w, h) = prev.rect;
        match prev.dispose {
            gif::DisposalMethod::Background => {
                for y in t..(t + h).min(self.height) {
                    for x in l..(l + w).min(self.width) {
                        let i = ((y * self.width + x) * 4) as usize;
                        self.canvas[i..i + 4].fill(0);
                    }
                }
            }
            gif::DisposalMethod::Previous => {
                if let Some(b) = prev.backup {
                    let mut k = 0usize;
                    for y in t..(t + h).min(self.height) {
                        for x in l..(l + w).min(self.width) {
                            let i = ((y * self.width + x) * 4) as usize;
                            self.canvas[i..i + 4].copy_from_slice(&b[k..k + 4]);
                            k += 4;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn backup_rect(&self, l: u32, t: u32, w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in t..(t + h).min(self.height) {
            for x in l..(l + w).min(self.width) {
                let i = ((y * self.width + x) * 4) as usize;
                out.extend_from_slice(&self.canvas[i..i + 4]);
            }
        }
        out
    }

    fn apply(&mut self, info: FrameInfo) {
        self.dispose_prev();
        let backup = if info.dispose == gif::DisposalMethod::Previous {
            Some(self.backup_rect(info.left, info.top, info.width, info.height))
        } else {
            None
        };
        for y in 0..info.height {
            let cy = info.top + y;
            if cy >= self.height {
                break;
            }
            for x in 0..info.width {
                let cx = info.left + x;
                if cx >= self.width {
                    break;
                }
                let si = ((y * info.width + x) * 4) as usize;
                if si + 4 > info.buffer.len() || info.buffer[si + 3] == 0 {
                    continue;
                }
                let di = ((cy * self.width + cx) * 4) as usize;
                self.canvas[di..di + 4].copy_from_slice(&info.buffer[si..si + 4]);
            }
        }
        self.prev = Some(PrevFrame {
            rect: (info.left, info.top, info.width, info.height),
            dispose: info.dispose,
            backup,
        });
        let delay_ms = if info.delay_cs == 0 { 100 } else { info.delay_cs as u64 * 10 };
        self.next_due = Instant::now() + Duration::from_millis(delay_ms.max(20));
    }

    pub fn next_due(&self) -> Option<Instant> {
        Some(self.next_due)
    }

    pub fn update(&mut self) -> Option<Frame> {
        if Instant::now() < self.next_due {
            return None;
        }
        let info = match self.read_one() {
            Some(i) => i,
            None => {
                self.restart();
                match self.read_one() {
                    Some(i) => i,
                    None => {
                        // Corrupt or empty GIF: retry at a slow pace instead of spinning.
                        self.next_due = Instant::now() + Duration::from_millis(500);
                        return None;
                    }
                }
            }
        };
        self.apply(info);
        Some(Frame::Rgba {
            data: self.canvas.clone(),
            width: self.width,
            height: self.height,
        })
    }
}
