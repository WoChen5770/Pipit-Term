use std::sync::{Arc, OnceLock};

use gpui_kit::{Image, ImageFormat};
use pipit_core::HostOs;

pub(super) const HOST_OS_PROBE_VERSION: u8 = 2;

pub(super) const HOST_OS_PROBE: &str = r#"
printf 'PIPIT_KERNEL='; uname -s 2>/dev/null
if [ -r /etc/os-release ]; then head -n 32 /etc/os-release; fi
if [ -r /etc/trim_version ] || [ -r /etc/fnos-release ] || [ -d /usr/trim ]; then
    printf '\nPIPIT_SYSTEM=fnos\n'
elif [ -r /etc.defaults/VERSION ] && [ -d /usr/syno ]; then
    printf '\nPIPIT_SYSTEM=synology\n'
elif [ -r /etc/version ] && grep -qiE 'TrueNAS|FreeNAS' /etc/version; then
    printf '\nPIPIT_SYSTEM=truenas\n'
elif [ -r /etc/unraid-version ]; then
    printf '\nPIPIT_SYSTEM=unraid\n'
elif [ -r /etc/openmediavault/config.xml ]; then
    printf '\nPIPIT_SYSTEM=openmediavault\n'
elif [ -d /usr/share/pve-manager ] || [ -r /etc/pve/.version ]; then
    printf '\nPIPIT_SYSTEM=proxmox\n'
elif [ -r /etc/openwrt_release ]; then
    if grep -qi immortalwrt /etc/openwrt_release; then
        printf '\nPIPIT_SYSTEM=immortalwrt\n'
    else
        printf '\nPIPIT_SYSTEM=openwrt\n'
    fi
fi
"#;

fn bundled_system(system: HostOs) -> Option<(ImageFormat, &'static [u8])> {
    macro_rules! asset {
        ($format:ident, $file:literal) => {
            Some((
                ImageFormat::$format,
                include_bytes!(concat!("../../../../assets/host-systems/", $file)),
            ))
        };
    }
    match system {
        HostOs::Server => None,
        HostOs::Windows => asset!(Svg, "windows.svg"),
        HostOs::MacOs => asset!(Ico, "macos.ico"),
        HostOs::Linux => asset!(Png, "linux.png"),
        HostOs::Ubuntu => asset!(Png, "ubuntu.png"),
        HostOs::Debian => asset!(Svg, "debian.svg"),
        HostOs::Alpine => asset!(Svg, "alpine.svg"),
        HostOs::CentOs => asset!(Svg, "centos.svg"),
        HostOs::Fedora => asset!(Ico, "fedora.ico"),
        HostOs::Arch => asset!(Png, "arch.png"),
        HostOs::Rocky => asset!(Png, "rocky.png"),
        HostOs::Alma => asset!(Png, "alma.png"),
        HostOs::OpenSuse => asset!(Ico, "opensuse.ico"),
        HostOs::FnOs => asset!(Ico, "fnos.ico"),
        HostOs::Synology => asset!(Png, "synology.png"),
        HostOs::TrueNas => asset!(Png, "truenas.png"),
        HostOs::Unraid => asset!(Ico, "unraid.ico"),
        HostOs::OpenMediaVault => asset!(Svg, "openmediavault.svg"),
        HostOs::OpenWrt => asset!(Svg, "openwrt.svg"),
        HostOs::ImmortalWrt => asset!(Png, "immortalwrt.png"),
        HostOs::Proxmox => asset!(Svg, "proxmox.svg"),
        HostOs::FreeBsd => asset!(Svg, "freebsd.svg"),
    }
}

fn system_image(format: ImageFormat, bytes: &[u8]) -> Image {
    if format == ImageFormat::Svg {
        let svg = std::str::from_utf8(bytes).expect("bundled SVG must be UTF-8");
        let root = regex::Regex::new(r"(?s)<svg\b[^>]*>").unwrap();
        let dimensions = regex::Regex::new(r#"\s(?:width|height)\s*=\s*["'][^"']*["']"#).unwrap();
        let normalized = root.replace(svg, |captures: &regex::Captures| {
            let tag = dimensions.replace_all(&captures[0], "");
            format!(
                "{} width=\"128\" height=\"128\">",
                tag.trim_end_matches('>')
            )
        });
        Image::from_bytes(format, normalized.as_bytes().to_vec())
    } else {
        Image::from_bytes(format, bytes.to_vec())
    }
}

pub(super) fn host_os_image(system: HostOs) -> Option<Arc<Image>> {
    static IMAGES: OnceLock<Vec<(HostOs, Arc<Image>)>> = OnceLock::new();
    IMAGES
        .get_or_init(|| {
            HostOs::ALL
                .into_iter()
                .filter_map(|system| {
                    let (format, bytes) = bundled_system(system)?;
                    Some((system, Arc::new(system_image(format, bytes))))
                })
                .collect()
        })
        .iter()
        .find(|(candidate, _)| *candidate == system)
        .map(|(_, image)| image.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn bundled_system_marks_decode_in_original_colors(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            let mut colored = 0;
            for system in HostOs::ALL {
                let Some((format, bytes)) = bundled_system(system) else {
                    assert_eq!(system, HostOs::Server);
                    continue;
                };
                let image = system_image(format, bytes)
                    .to_image_data(cx.svg_renderer())
                    .unwrap_or_else(|error| panic!("{}: {error}", system.name()));
                assert!(image.size(0).width <= gpui_kit::DevicePixels(512));
                let pixels = image.as_bytes(0).unwrap();
                assert!(
                    pixels.chunks_exact(4).any(|pixel| pixel[3] > 0),
                    "{}",
                    system.name()
                );
                if pixels
                    .chunks_exact(4)
                    .any(|pixel| pixel[3] > 0 && pixel[0].abs_diff(pixel[1]) > 12)
                {
                    colored += 1;
                }
                assert!(Arc::ptr_eq(
                    &host_os_image(system).unwrap(),
                    &host_os_image(system).unwrap()
                ));
            }
            assert!(colored >= 16, "system marks must retain their brand colors");
        });
    }

    #[test]
    fn source_manifest_covers_the_bundled_catalog() {
        let sources: serde_json::Value =
            serde_json::from_str(include_str!("../../../../assets/host-systems/sources.json"))
                .unwrap();
        let sources = sources.as_array().unwrap();
        assert_eq!(sources.len(), HostOs::ALL.len() - 1);
        for source in sources {
            let file = source["file"].as_str().unwrap();
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../assets/host-systems")
                .join(file);
            assert!(std::fs::metadata(path).unwrap().len() > 0, "{file}");
            assert!(source["url"].as_str().unwrap().starts_with("https://"));
            assert!(source["brand"].as_str().unwrap().starts_with("https://"));
        }
    }
}
