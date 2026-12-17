//! Bundled icon assets drawn with a slightly heavier stroke so small icons stay crisp.

use std::borrow::Cow;

use gpui_kit::assets::AllAssets;
use gpui_kit::{AssetSource, Result, SharedString};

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
        let Some(start) = asset
            .windows(LUCIDE_STROKE.len())
            .position(|window| window == LUCIDE_STROKE)
        else {
            return Ok(Some(asset));
        };
        let mut bytes = asset.into_owned();
        bytes.splice(
            start..start + LUCIDE_STROKE.len(),
            CRISP_STROKE.iter().copied(),
        );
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
}
