//! Bundled icon assets drawn with a slightly heavier stroke so small icons stay crisp.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use gpui_kit::assets::AllAssets;
use gpui_kit::{AssetSource, RenderImage, Result, SharedString};

const APP_LOGO_PNG: &[u8] = include_bytes!("../../../assets/icons/pipit-term-1024.png");
static APP_LOGO_IMAGE: OnceLock<Arc<RenderImage>> = OnceLock::new();

pub(crate) fn app_logo_image() -> Arc<RenderImage> {
    APP_LOGO_IMAGE
        .get_or_init(|| {
            let image = image::load_from_memory_with_format(APP_LOGO_PNG, image::ImageFormat::Png)
                .expect("bundled Pipit Term logo must decode")
                .into_rgba8();
            let resized =
                image::imageops::resize(&image, 128, 128, image::imageops::FilterType::Lanczos3);
            let (width, height) = resized.dimensions();
            let mut pixels = resized.into_raw();
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            let frame = image::Frame::new(
                image::RgbaImage::from_raw(width, height, pixels)
                    .expect("resized logo must keep its pixel buffer"),
            );
            Arc::new(RenderImage::new(vec![frame]))
        })
        .clone()
}

/// Lucide draws with a 2-unit stroke on a 24-unit canvas. Below roughly 18px that stroke lands
/// near one logical pixel and reads as a faint line. This source serves the bundled catalog with
/// that stroke widened to 2.25 units. Fill-based icons and non-icon assets are returned unchanged.
#[derive(Clone, Copy, Debug, Default)]
pub struct CrispIconAssets;

const LUCIDE_STROKE: &[u8] = b"stroke-width=\"2\"";
const CRISP_STROKE: &[u8] = b"stroke-width=\"2.25\"";

impl AssetSource for CrispIconAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let Some(asset) = AllAssets.load(path)? else {
            return Ok(None);
        };
        if !(path.starts_with("icons/") && path.ends_with(".svg")) {
            return Ok(Some(asset));
        }
        let mut bytes = asset.into_owned();
        let mut cursor = 0;
        let mut replaced = false;
        while cursor + LUCIDE_STROKE.len() <= bytes.len() {
            if let Some(rel) = bytes[cursor..]
                .windows(LUCIDE_STROKE.len())
                .position(|window| window == LUCIDE_STROKE)
            {
                let start = cursor + rel;
                bytes.splice(
                    start..start + LUCIDE_STROKE.len(),
                    CRISP_STROKE.iter().copied(),
                );
                cursor = start + CRISP_STROKE.len();
                replaced = true;
            } else {
                break;
            }
        }
        if !replaced {
            return Ok(Some(Cow::Owned(bytes)));
        }
        Ok(Some(Cow::Owned(bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        AllAssets.list(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widens_only_the_lucide_stroke_attribute() {
        let icon = AllAssets
            .load("icons/layout-dashboard.svg")
            .unwrap()
            .unwrap();
        let crisp = CrispIconAssets
            .load("icons/layout-dashboard.svg")
            .unwrap()
            .unwrap();
        let expected = String::from_utf8(icon.to_vec())
            .unwrap()
            .replace("stroke-width=\"2\"", "stroke-width=\"2.25\"");
        assert_ne!(crisp.as_ref(), icon.as_ref());
        assert_eq!(crisp.as_ref(), expected.as_bytes());
    }

    #[test]
    fn app_logo_is_embedded_as_a_colored_raster() {
        let image = app_logo_image();
        let pixels = image.as_bytes(0).expect("logo must contain one frame");
        assert_eq!(pixels.len(), 128 * 128 * 4);
        assert!(
            pixels
                .chunks_exact(4)
                .any(|pixel| pixel[3] > 0 && pixel[0].abs_diff(pixel[1]) > 12)
        );
    }
}
