use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::FairMutex;
use pipit_core::DesktopGeometry;

/// Contiguous BGRA8888 framebuffer snapshot ready for GPU presentation without channel swaps.
#[derive(Debug, Clone)]
pub struct FrameBufferSnapshot {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub generation: u64,
}

struct InnerBuffer {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    generation: u64,
}

/// Persistent thread-safe BGRA8888 framebuffer protected by `FairMutex` with 1-slot coalesced wakeups.
pub struct DesktopFrameBuffer {
    inner: FairMutex<InnerBuffer>,
    wake_tx: async_channel::Sender<()>,
    wake_rx: async_channel::Receiver<()>,
    last_user_input_ms: AtomicU64,
}

pub const MAX_FB_WIDTH: u32 = 8192;
pub const MAX_FB_HEIGHT: u32 = 8192;
pub const MAX_FB_PIXELS: usize = 33_554_432; // 32M pixels (128 MiB BGRA)

fn clamp_fb_dimensions(width: u32, height: u32) -> (u32, u32) {
    let w = width.clamp(1, MAX_FB_WIDTH);
    let h = height.clamp(1, MAX_FB_HEIGHT);
    if (w as usize).saturating_mul(h as usize) > MAX_FB_PIXELS {
        let clamped_h = (MAX_FB_PIXELS / (w as usize)).max(1) as u32;
        (w, clamped_h)
    } else {
        (w, h)
    }
}

impl DesktopFrameBuffer {
    pub fn new(width: u32, height: u32) -> Arc<Self> {
        let (w, h) = clamp_fb_dimensions(width, height);
        let (wake_tx, wake_rx) = async_channel::bounded(1);
        Arc::new(Self {
            inner: FairMutex::new(InnerBuffer {
                width: w,
                height: h,
                bgra: vec![0_u8; (w as usize) * (h as usize) * 4],
                generation: 0,
            }),
            wake_tx,
            wake_rx,
            last_user_input_ms: AtomicU64::new(0),
        })
    }

    pub fn geometry(&self) -> DesktopGeometry {
        let g = self.inner.lock();
        DesktopGeometry {
            width: g.width,
            height: g.height,
            scale_factor: 1,
        }
    }

    pub fn resize(&self, width: u32, height: u32) {
        let (w, h) = clamp_fb_dimensions(width, height);
        let mut g = self.inner.lock();
        if g.width == w && g.height == h {
            return;
        }
        g.width = w;
        g.height = h;
        g.bgra = vec![0_u8; (w as usize) * (h as usize) * 4];
        g.generation += 1;
        drop(g);
        let _ = self.wake_tx.try_send(());
    }

    /// Blit a BGRA8888 dirty rectangle into the framebuffer, clamping out-of-bounds coordinates safely.
    pub fn blit_bgra(&self, x: u32, y: u32, rect_w: u32, rect_h: u32, src_bgra: &[u8]) {
        let mut g = self.inner.lock();
        if x >= g.width || y >= g.height || rect_w == 0 || rect_h == 0 {
            return;
        }
        let copy_w = rect_w.min(g.width - x) as usize;
        let copy_h = rect_h.min(g.height - y) as usize;
        let dst_stride = (g.width as usize) * 4;
        let src_stride = (rect_w as usize) * 4;

        for row in 0..copy_h {
            let src_off = row * src_stride;
            let dst_off = ((y as usize) + row) * dst_stride + (x as usize) * 4;
            let byte_len = copy_w * 4;
            if src_off + byte_len <= src_bgra.len() && dst_off + byte_len <= g.bgra.len() {
                g.bgra[dst_off..dst_off + byte_len]
                    .copy_from_slice(&src_bgra[src_off..src_off + byte_len]);
            }
        }
        g.generation += 1;
        drop(g);
        let _ = self.wake_tx.try_send(());
    }

    /// Blit an RGBA8888 dirty rectangle, converting to native BGRA8888 in-place during copy.
    pub fn blit_rgba_as_bgra(&self, x: u32, y: u32, rect_w: u32, rect_h: u32, src_rgba: &[u8]) {
        let mut g = self.inner.lock();
        if x >= g.width || y >= g.height || rect_w == 0 || rect_h == 0 {
            return;
        }
        let copy_w = rect_w.min(g.width - x) as usize;
        let copy_h = rect_h.min(g.height - y) as usize;
        let dst_stride = (g.width as usize) * 4;
        let Some(src_stride) = (rect_w as usize).checked_mul(4) else {
            return;
        };
        let byte_len = copy_w * 4;

        for row in 0..copy_h {
            let Some(src_off) = row.checked_mul(src_stride) else {
                break;
            };
            let dst_off = ((y as usize) + row) * dst_stride + (x as usize) * 4;
            if let Some(src_end) = src_off.checked_add(byte_len)
                && src_end <= src_rgba.len()
                && dst_off + byte_len <= g.bgra.len()
            {
                let dst_row = &mut g.bgra[dst_off..dst_off + byte_len];
                let src_row = &src_rgba[src_off..src_end];
                for (dst, src) in dst_row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src_row.as_chunks::<4>().0.iter())
                {
                    dst[0] = src[2]; // B
                    dst[1] = src[1]; // G
                    dst[2] = src[0]; // R
                    dst[3] = src[3]; // A
                }
            }
        }
        g.generation += 1;
        drop(g);
        let _ = self.wake_tx.try_send(());
    }

    /// Copy a `w x h` BGRA8888 region from `(src_x, src_y)` to `(dst_x, dst_y)` atomically
    /// without cloning the full framebuffer, returning the copied `w * h * 4` rect buffer.
    pub fn copy_rect(
        &self,
        src_x: u32,
        src_y: u32,
        dst_x: u32,
        dst_y: u32,
        w: u32,
        h: u32,
    ) -> Vec<u8> {
        if w > MAX_FB_WIDTH || h > MAX_FB_HEIGHT {
            return Vec::new();
        }
        let Some(pixels) = (w as usize).checked_mul(h as usize) else {
            return Vec::new();
        };
        if pixels > MAX_FB_PIXELS {
            return Vec::new();
        }
        let Some(byte_len) = pixels.checked_mul(4) else {
            return Vec::new();
        };
        let mut rect = vec![0_u8; byte_len];
        if byte_len == 0 {
            return rect;
        }
        let mut g = self.inner.lock();
        let fb_w = g.width as usize;
        let fb_h = g.height as usize;
        let fb_stride = fb_w * 4;
        let rect_stride = (w as usize) * 4;

        // 1. Extract source rectangle into temporary `rect` (safe for overlapping src/dst)
        if (src_x as usize) < fb_w && (src_y as usize) < fb_h {
            let copy_w = (w as usize).min(fb_w - src_x as usize);
            let copy_h = (h as usize).min(fb_h - src_y as usize);
            let copy_bytes = copy_w * 4;
            for row in 0..copy_h {
                let src_off = ((src_y as usize) + row) * fb_stride + (src_x as usize) * 4;
                let dst_off = row * rect_stride;
                if src_off + copy_bytes <= g.bgra.len() && dst_off + copy_bytes <= rect.len() {
                    rect[dst_off..dst_off + copy_bytes]
                        .copy_from_slice(&g.bgra[src_off..src_off + copy_bytes]);
                }
            }
        }

        // 2. Blit extracted rectangle into destination region
        if (dst_x as usize) < fb_w && (dst_y as usize) < fb_h {
            let copy_w = (w as usize).min(fb_w - dst_x as usize);
            let copy_h = (h as usize).min(fb_h - dst_y as usize);
            let copy_bytes = copy_w * 4;
            for row in 0..copy_h {
                let src_off = row * rect_stride;
                let dst_off = ((dst_y as usize) + row) * fb_stride + (dst_x as usize) * 4;
                if src_off + copy_bytes <= rect.len() && dst_off + copy_bytes <= g.bgra.len() {
                    g.bgra[dst_off..dst_off + copy_bytes]
                        .copy_from_slice(&rect[src_off..src_off + copy_bytes]);
                }
            }
            g.generation += 1;
            drop(g);
            let _ = self.wake_tx.try_send(());
        }

        rect
    }

    pub fn generation(&self) -> u64 {
        self.inner.lock().generation
    }

    pub fn snapshot(&self) -> FrameBufferSnapshot {
        let g = self.inner.lock();
        FrameBufferSnapshot {
            width: g.width,
            height: g.height,
            bgra: g.bgra.clone(),
            generation: g.generation,
        }
    }

    /// Record a direct local user mouse/keyboard event (used for MCP human-takeover guard).
    pub fn record_user_input(&self) {
        let now = pipit_core::now_ms().max(0) as u64;
        self.last_user_input_ms.store(now, Ordering::Relaxed);
    }

    /// Epoch milliseconds of the most recent local user input on this desktop canvas.
    pub fn last_user_input_ms(&self) -> u64 {
        self.last_user_input_ms.load(Ordering::Relaxed)
    }

    pub fn wake_receiver(&self) -> async_channel::Receiver<()> {
        self.wake_rx.clone()
    }
}

/// Clamp a logical `(x, y)` coordinate into `[0, width - 1] x [0, height - 1]`.
pub fn clamp_pointer(x: i32, y: i32, width: u32, height: u32) -> (u16, u16) {
    let cx = x.clamp(0, width.saturating_sub(1) as i32) as u16;
    let cy = y.clamp(0, height.saturating_sub(1) as i32) as u16;
    (cx, cy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framebuffer_blits_rgba_as_bgra_and_clamps_bounds() {
        let fb = DesktopFrameBuffer::new(4, 4);
        // 2x1 RGBA red pixel (255, 0, 0, 255) + green pixel (0, 255, 0, 255)
        let rgba = [255, 0, 0, 255, 0, 255, 0, 255];
        fb.blit_rgba_as_bgra(1, 2, 2, 1, &rgba);

        let snap = fb.snapshot();
        assert_eq!(snap.generation, 1);
        let idx = (2 * 4 + 1) * 4;
        // BGRA order for red: [0, 0, 255, 255]
        assert_eq!(&snap.bgra[idx..idx + 4], &[0, 0, 255, 255]);
        assert_eq!(&snap.bgra[idx + 4..idx + 8], &[0, 255, 0, 255]);

        // Out-of-bounds blit does not panic
        fb.blit_bgra(100, 100, 4, 4, &rgba);
        assert_eq!(clamp_pointer(-10, 9999, 1280, 720), (0, 719));
    }
}
