//! Clipboard payload codecs and fingerprint helpers for `CLIPRDR` Phase 1 formats.
//!
//! Handles:
//! - UTF-8 ↔ `CF_UNICODETEXT` (UTF-16LE with NUL terminator and `\r\n` ↔ `\n` normalization)
//! - PNG ↔ `CF_DIB` (40-byte `BITMAPINFOHEADER` without 14-byte BMP file header)
//! - TIFF → PNG (for macOS pasteboards that publish only `NSPasteboardTypeTIFF`)
//! - SHA-256 payload fingerprinting for echo-loop suppression

use std::io::Cursor;

use image::codecs::bmp::BmpEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageDecoder as _, ImageEncoder as _, ImageFormat, ImageReader, Limits};
use sha2::{Digest as _, Sha256};
use thiserror::Error;

/// Registered clipboard format name for PNG payloads across Windows/RDP/X11/Wayland.
pub const FORMAT_NAME_PNG: &str = "PNG";

/// Local private-range format ID (`0xC000..=0xFFFF`) used when advertising `"PNG"`.
pub const LOCAL_FORMAT_ID_PNG: u32 = 0xC050;

const BITMAPFILEHEADER_SIZE: usize = 14;
const BITMAPINFOHEADER_SIZE: u32 = 40;
const BITMAPV2INFOHEADER_SIZE: u32 = 52;
const BITMAPV3INFOHEADER_SIZE: u32 = 56;
const BITMAPV4HEADER_SIZE: u32 = 108;
const BITMAPV5HEADER_SIZE: u32 = 124;

const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;

const MAX_IMAGE_DIMENSION: u32 = 16_384;
const MAX_DECODED_IMAGE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

/// Payload category tag used to domain-separate SHA-256 echo fingerprints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PayloadKind {
    Text = 1,
    ImagePng = 2,
    Files = 3,
}

/// Errors produced when validating or converting clipboard format payloads.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum FormatError {
    #[error("payload exceeds size limit ({actual} bytes > {limit} bytes)")]
    SizeLimitExceeded { actual: usize, limit: usize },

    #[error("invalid clipboard payload: {0}")]
    InvalidPayload(String),

    #[error("image conversion failed: {0}")]
    ImageCodec(String),
}

/// Compute a domain-separated SHA-256 digest of a clipboard payload for echo suppression.
pub fn compute_payload_fingerprint(kind: PayloadKind, bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update([kind as u8]);
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
    hasher.finalize().into()
}

/// Normalize CRLF (`\r\n`) and bare CR (`\r`) line endings to LF (`\n`).
pub fn normalize_newlines_to_lf(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

/// Normalize LF (`\n`) and bare CR (`\r`) line endings to CRLF (`\r\n`) for Windows `CF_UNICODETEXT`.
pub fn normalize_newlines_to_crlf(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + input.matches('\n').count());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push_str("\r\n");
        } else if ch == '\n' {
            out.push_str("\r\n");
        } else {
            out.push(ch);
        }
    }
    out
}

/// Encode UTF-8 text into `CF_UNICODETEXT` (UTF-16LE, CRLF line endings, trailing NUL terminator).
///
/// `max_utf8_bytes` bounds the source UTF-8 text size before conversion.
pub fn encode_cf_unicodetext(text: &str, max_utf8_bytes: usize) -> Result<Vec<u8>, FormatError> {
    if text.len() > max_utf8_bytes {
        return Err(FormatError::SizeLimitExceeded {
            actual: text.len(),
            limit: max_utf8_bytes,
        });
    }
    let normalized = normalize_newlines_to_crlf(text);
    let mut bytes = Vec::with_capacity(normalized.len().saturating_mul(2).saturating_add(2));
    for unit in normalized.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes.extend_from_slice(&0_u16.to_le_bytes());
    Ok(bytes)
}

/// Decode `CF_UNICODETEXT` bytes (UTF-16LE with optional trailing NUL) into LF-normalized UTF-8.
///
/// Rejects odd-length buffers, invalid UTF-16 surrogate sequences, and payloads exceeding
/// `max_utf8_bytes` (or a conservative UTF-16 wire bound derived from it).
pub fn decode_cf_unicodetext(bytes: &[u8], max_utf8_bytes: usize) -> Result<String, FormatError> {
    let max_wire_bytes = max_utf8_bytes.saturating_mul(2).saturating_add(4);
    if bytes.len() > max_wire_bytes {
        return Err(FormatError::SizeLimitExceeded {
            actual: bytes.len(),
            limit: max_wire_bytes,
        });
    }
    if bytes.is_empty() {
        return Ok(String::new());
    }
    if !bytes.len().is_multiple_of(2) {
        return Err(FormatError::InvalidPayload(format!(
            "CF_UNICODETEXT has odd byte length ({})",
            bytes.len()
        )));
    }

    let mut units = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }

    let raw = String::from_utf16(&units)
        .map_err(|e| FormatError::InvalidPayload(format!("invalid UTF-16LE text: {e}")))?;
    let normalized = normalize_newlines_to_lf(&raw);
    if normalized.len() > max_utf8_bytes {
        return Err(FormatError::SizeLimitExceeded {
            actual: normalized.len(),
            limit: max_utf8_bytes,
        });
    }
    Ok(normalized)
}

/// Convert PNG bytes into a Windows `CF_DIB` payload (40-byte `BITMAPINFOHEADER` + 24-bit RGB
/// pixels, with the 14-byte `BITMAPFILEHEADER` stripped).
pub fn png_to_dib(png_bytes: &[u8], max_output_bytes: usize) -> Result<Vec<u8>, FormatError> {
    let decoded = decode_image_bounded(png_bytes, ImageFormat::Png)?;
    let rgb = decoded.to_rgb8();
    let (width, height) = rgb.dimensions();

    let mut bmp_buf = Vec::new();
    let mut encoder = BmpEncoder::new(&mut bmp_buf);
    encoder
        .encode(rgb.as_raw(), width, height, ExtendedColorType::Rgb8)
        .map_err(|e| FormatError::ImageCodec(format!("BMP encode failed: {e}")))?;

    if bmp_buf.len() < BITMAPFILEHEADER_SIZE + BITMAPINFOHEADER_SIZE as usize
        || &bmp_buf[0..2] != b"BM"
    {
        return Err(FormatError::ImageCodec(
            "BMP encoder produced unexpected header".to_string(),
        ));
    }

    let dib = bmp_buf[BITMAPFILEHEADER_SIZE..].to_vec();
    let header_size = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]);
    if header_size != BITMAPINFOHEADER_SIZE {
        return Err(FormatError::ImageCodec(format!(
            "expected 40-byte BITMAPINFOHEADER, got {header_size}"
        )));
    }
    if dib.len() > max_output_bytes {
        return Err(FormatError::SizeLimitExceeded {
            actual: dib.len(),
            limit: max_output_bytes,
        });
    }
    Ok(dib)
}

/// Convert a Windows `CF_DIB` or `CF_DIBV5` payload (without 14-byte `BM` file header) into PNG.
pub fn dib_to_png(
    dib_bytes: &[u8],
    max_input_bytes: usize,
    max_output_bytes: usize,
) -> Result<Vec<u8>, FormatError> {
    if dib_bytes.len() > max_input_bytes {
        return Err(FormatError::SizeLimitExceeded {
            actual: dib_bytes.len(),
            limit: max_input_bytes,
        });
    }
    if dib_bytes.len() < BITMAPINFOHEADER_SIZE as usize {
        return Err(FormatError::InvalidPayload(format!(
            "DIB payload too short ({} bytes)",
            dib_bytes.len()
        )));
    }

    let header_size = u32::from_le_bytes([dib_bytes[0], dib_bytes[1], dib_bytes[2], dib_bytes[3]]);
    if header_size < BITMAPINFOHEADER_SIZE || (header_size as usize) > dib_bytes.len() {
        return Err(FormatError::InvalidPayload(format!(
            "unsupported or truncated DIB header size ({header_size})"
        )));
    }

    let bit_count = u16::from_le_bytes([dib_bytes[14], dib_bytes[15]]);
    let compression = u32::from_le_bytes([
        dib_bytes[16],
        dib_bytes[17],
        dib_bytes[18],
        dib_bytes[19],
    ]);
    let colors_used = u32::from_le_bytes([
        dib_bytes[32],
        dib_bytes[33],
        dib_bytes[34],
        dib_bytes[35],
    ]);

    let extra_bytes: usize = if bit_count <= 8 && bit_count > 0 {
        let entry_count = if colors_used != 0 {
            colors_used
        } else {
            1_u32.checked_shl(u32::from(bit_count)).ok_or_else(|| {
                FormatError::InvalidPayload("invalid DIB palette bit count".to_string())
            })?
        };
        (entry_count as usize)
            .checked_mul(4)
            .ok_or_else(|| FormatError::InvalidPayload("DIB palette size overflow".to_string()))?
    } else if header_size == BITMAPINFOHEADER_SIZE {
        match compression {
            BI_BITFIELDS => 12,
            BI_ALPHABITFIELDS => 16,
            _ => 0,
        }
    } else if matches!(
        header_size,
        BITMAPV2INFOHEADER_SIZE
            | BITMAPV3INFOHEADER_SIZE
            | BITMAPV4HEADER_SIZE
            | BITMAPV5HEADER_SIZE
    ) {
        0
    } else {
        0
    };

    let pixel_offset = BITMAPFILEHEADER_SIZE
        .checked_add(header_size as usize)
        .and_then(|v| v.checked_add(extra_bytes))
        .ok_or_else(|| FormatError::InvalidPayload("DIB pixel offset overflow".to_string()))?;
    let total_size = BITMAPFILEHEADER_SIZE
        .checked_add(dib_bytes.len())
        .ok_or_else(|| FormatError::InvalidPayload("DIB total size overflow".to_string()))?;
    if pixel_offset > total_size || total_size > u32::MAX as usize {
        return Err(FormatError::InvalidPayload(format!(
            "DIB pixel offset ({pixel_offset}) exceeds BMP size ({total_size})"
        )));
    }

    let mut bmp_buf = Vec::with_capacity(total_size);
    bmp_buf.extend_from_slice(b"BM");
    bmp_buf.extend_from_slice(&(total_size as u32).to_le_bytes());
    bmp_buf.extend_from_slice(&0_u32.to_le_bytes());
    bmp_buf.extend_from_slice(&(pixel_offset as u32).to_le_bytes());
    bmp_buf.extend_from_slice(dib_bytes);

    let decoded = decode_image_bounded(&bmp_buf, ImageFormat::Bmp)?;
    encode_dynamic_image_to_png(&decoded, max_output_bytes)
}

/// Convert TIFF image bytes (commonly published by macOS `NSPasteboardTypeTIFF`) into PNG bytes.
pub fn tiff_to_png(
    tiff_bytes: &[u8],
    max_input_bytes: usize,
    max_output_bytes: usize,
) -> Result<Vec<u8>, FormatError> {
    if tiff_bytes.len() > max_input_bytes {
        return Err(FormatError::SizeLimitExceeded {
            actual: tiff_bytes.len(),
            limit: max_input_bytes,
        });
    }
    let decoded = decode_image_bounded(tiff_bytes, ImageFormat::Tiff)?;
    encode_dynamic_image_to_png(&decoded, max_output_bytes)
}

/// Validate raw PNG bytes within size limits without re-encoding unnecessarily.
pub fn validate_png_bytes(png_bytes: &[u8], max_bytes: usize) -> Result<(), FormatError> {
    if png_bytes.len() > max_bytes {
        return Err(FormatError::SizeLimitExceeded {
            actual: png_bytes.len(),
            limit: max_bytes,
        });
    }
    let mut reader = ImageReader::new(Cursor::new(png_bytes));
    reader.set_format(ImageFormat::Png);
    reader.limits(image_decode_limits());
    let decoder = reader
        .into_decoder()
        .map_err(|e| FormatError::ImageCodec(format!("invalid PNG header: {e}")))?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || w > MAX_IMAGE_DIMENSION || h > MAX_IMAGE_DIMENSION {
        return Err(FormatError::InvalidPayload(format!(
            "unsupported PNG dimensions {w}x{h}"
        )));
    }
    Ok(())
}

fn image_decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODED_IMAGE_ALLOC_BYTES);
    limits
}

fn decode_image_bounded(
    bytes: &[u8],
    format: ImageFormat,
) -> Result<image::DynamicImage, FormatError> {
    let mut reader = ImageReader::new(Cursor::new(bytes));
    reader.set_format(format);
    reader.limits(image_decode_limits());
    reader
        .decode()
        .map_err(|e| FormatError::ImageCodec(format!("{format:?} decode failed: {e}")))
}

fn encode_dynamic_image_to_png(
    image: &image::DynamicImage,
    max_output_bytes: usize,
) -> Result<Vec<u8>, FormatError> {
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut png_buf = Vec::new();
    let encoder = PngEncoder::new(&mut png_buf);
    encoder
        .write_image(rgba.as_raw(), width, height, ExtendedColorType::Rgba8)
        .map_err(|e| FormatError::ImageCodec(format!("PNG encode failed: {e}")))?;
    if png_buf.len() > max_output_bytes {
        return Err(FormatError::SizeLimitExceeded {
            actual: png_buf.len(),
            limit: max_output_bytes,
        });
    }
    Ok(png_buf)
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;

    fn make_sample_png(width: u32, height: u32) -> Vec<u8> {
        let mut img = RgbaImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                let r = ((x * 50) % 256) as u8;
                let g = ((y * 70) % 256) as u8;
                let b = (((x + y) * 30) % 256) as u8;
                img.put_pixel(x, y, Rgba([r, g, b, 255]));
            }
        }
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(img.as_raw(), width, height, ExtendedColorType::Rgba8)
            .unwrap();
        out
    }

    #[test]
    fn cf_unicodetext_roundtrips_ascii_cjk_and_multiline() {
        let samples = [
            "",
            "hello world",
            "你好，远程桌面！🚀",
            "line1\nline2\r\nline3\rline4",
        ];
        for sample in samples {
            let encoded = encode_cf_unicodetext(sample, 4096).unwrap();
            assert!(encoded.len().is_multiple_of(2));
            assert_eq!(&encoded[encoded.len() - 2..], &[0, 0]);
            let decoded = decode_cf_unicodetext(&encoded, 4096).unwrap();
            assert_eq!(decoded, normalize_newlines_to_lf(sample));
        }

        let multiline = encode_cf_unicodetext("a\nb\nc", 1024).unwrap();
        let raw_units: Vec<u16> = multiline
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let as_str = String::from_utf16(&raw_units[..raw_units.len() - 1]).unwrap();
        assert_eq!(as_str, "a\r\nb\r\nc");
    }

    #[test]
    fn cf_unicodetext_stops_at_nul_and_rejects_malformed_or_oversize() {
        let mut with_trailing = encode_cf_unicodetext("first", 1024).unwrap();
        with_trailing.extend_from_slice(&encode_cf_unicodetext("ignored", 1024).unwrap());
        assert_eq!(decode_cf_unicodetext(&with_trailing, 1024).unwrap(), "first");

        // Odd length rejected.
        assert!(matches!(
            decode_cf_unicodetext(&[b'a', 0, b'b'], 1024),
            Err(FormatError::InvalidPayload(_))
        ));

        // Lone surrogate rejected.
        assert!(matches!(
            decode_cf_unicodetext(&[0x00, 0xD8, 0x00, 0x00], 1024),
            Err(FormatError::InvalidPayload(_))
        ));

        // Oversize rejected on both encode and decode.
        assert!(matches!(
            encode_cf_unicodetext("123456", 5),
            Err(FormatError::SizeLimitExceeded { .. })
        ));
        let encoded = encode_cf_unicodetext("123456", 100).unwrap();
        assert!(matches!(
            decode_cf_unicodetext(&encoded, 5),
            Err(FormatError::SizeLimitExceeded { .. })
        ));
    }

    #[test]
    fn png_and_dib_roundtrip_preserves_dimensions_and_rgb_pixels() {
        let png = make_sample_png(7, 5);
        let dib = png_to_dib(&png, 1024 * 1024).unwrap();
        // Verify 40-byte BITMAPINFOHEADER without BM file header.
        assert_eq!(u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]), 40);
        assert_eq!(i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]), 7);
        assert_eq!(i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]), 5);

        let roundtrip_png = dib_to_png(&dib, 1024 * 1024, 1024 * 1024).unwrap();
        let orig = decode_image_bounded(&png, ImageFormat::Png)
            .unwrap()
            .to_rgb8();
        let back = decode_image_bounded(&roundtrip_png, ImageFormat::Png)
            .unwrap()
            .to_rgb8();
        assert_eq!(orig.dimensions(), back.dimensions());
        assert_eq!(orig.as_raw(), back.as_raw());
    }

    #[test]
    fn dib_rejects_malformed_and_oversize_inputs() {
        assert!(matches!(
            dib_to_png(&[1, 2, 3], 1024, 1024),
            Err(FormatError::InvalidPayload(_))
        ));

        let mut bad_header = vec![0_u8; 40];
        bad_header[0..4].copy_from_slice(&12_u32.to_le_bytes());
        assert!(matches!(
            dib_to_png(&bad_header, 1024, 1024),
            Err(FormatError::InvalidPayload(_))
        ));

        let png = make_sample_png(4, 4);
        assert!(matches!(
            png_to_dib(&png, 16),
            Err(FormatError::SizeLimitExceeded { .. })
        ));
        let dib = png_to_dib(&png, 1024 * 1024).unwrap();
        assert!(matches!(
            dib_to_png(&dib, 16, 1024 * 1024),
            Err(FormatError::SizeLimitExceeded { .. })
        ));
    }

    #[test]
    fn fingerprint_separates_kind_and_content() {
        let a = compute_payload_fingerprint(PayloadKind::Text, b"abc");
        let b = compute_payload_fingerprint(PayloadKind::ImagePng, b"abc");
        let c = compute_payload_fingerprint(PayloadKind::Text, b"abd");
        assert_ne!(a, b);
        assert_ne!(a, c);
    }
}
