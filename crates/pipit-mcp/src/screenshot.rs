use std::io::Cursor;

use base64::Engine as _;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, RgbaImage};

/// Crop (using normalized `0..1000` coordinates if provided), scale to `max_width`,
/// and encode a BGRA8888 desktop framebuffer into base64 PNG.
pub fn encode_bgra_png(
    bgra: &[u8],
    width: u32,
    height: u32,
    region_thousandths: Option<(u32, u32, u32, u32)>,
    max_width: u32,
) -> Result<(String, u32, u32), String> {
    if width == 0 || height == 0 {
        return Err("Desktop framebuffer is empty".into());
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or("Framebuffer size overflow")?;
    if bgra.len() < expected {
        return Err("Desktop framebuffer buffer is incomplete".into());
    }

    let mut rgba = vec![0_u8; expected];
    for (src, dst) in bgra[..expected]
        .chunks_exact(4)
        .zip(rgba.chunks_exact_mut(4))
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }

    let full = RgbaImage::from_raw(width, height, rgba)
        .ok_or("Failed to construct RGBA image from framebuffer")?;
    let mut img = DynamicImage::ImageRgba8(full);

    if let Some((rx, ry, rw, rh)) = region_thousandths {
        let cx = ((rx.min(999) as u64 * width as u64) / 1000) as u32;
        let cy = ((ry.min(999) as u64 * height as u64) / 1000) as u32;
        let cw = (((rw.clamp(1, 1000) as u64 * width as u64) / 1000) as u32)
            .max(1)
            .min(width.saturating_sub(cx).max(1));
        let ch = (((rh.clamp(1, 1000) as u64 * height as u64) / 1000) as u32)
            .max(1)
            .min(height.saturating_sub(cy).max(1));
        img = img.crop_imm(cx, cy, cw, ch);
    }

    let cap_w = max_width.clamp(64, 1920);
    if img.width() > cap_w {
        let new_h =
            ((img.height() as u64 * cap_w as u64) / img.width().max(1) as u64).max(1) as u32;
        img = img.resize_exact(cap_w, new_h, FilterType::Triangle);
    }

    let out_w = img.width();
    let out_h = img.height();
    let mut bytes = Vec::new();
    img.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .map_err(|e| format!("PNG encoding failed: {e}"))?;

    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok((b64, out_w, out_h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_cropped_and_scaled_png() {
        let bgra = vec![0x80u8; 400 * 200 * 4];
        let (b64, w, h) =
            encode_bgra_png(&bgra, 400, 200, Some((250, 250, 500, 500)), 100).unwrap();
        assert_eq!(w, 100);
        assert_eq!(h, 50);
        assert!(!b64.is_empty());
    }
}
