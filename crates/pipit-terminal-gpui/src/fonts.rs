//! Application-local terminal font resources and the shared font catalog.
use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::{App, FontFeatures, FontStyle, FontWeight, Global, Pixels, Window, font, px};

pub const BUNDLED_FONT_FAMILIES: [&str; 6] = [
    "JetBrains Mono",
    "Fira Code",
    "Hack",
    "IBM Plex Mono",
    "Source Code Pro",
    "Inconsolata",
];
pub const SYMBOL_FONT_FAMILY: &str = "JetBrainsMono Nerd Font Mono";

// Retain upstream notices in the executable as well as beside the assets.
pub const FONT_LICENSES: [(&str, &str); 9] = [
    (
        "JetBrains Mono",
        include_str!("../../../assets/fonts/jetbrains-mono/OFL.txt"),
    ),
    (
        "Fira Code",
        include_str!("../../../assets/fonts/fira-code/OFL.txt"),
    ),
    (
        "Hack",
        include_str!("../../../assets/fonts/hack/LICENSE.txt"),
    ),
    (
        "IBM Plex Mono",
        include_str!("../../../assets/fonts/ibm-plex-mono/OFL.txt"),
    ),
    (
        "Source Code Pro",
        include_str!("../../../assets/fonts/source-code-pro/OFL.txt"),
    ),
    (
        "Inconsolata",
        include_str!("../../../assets/fonts/inconsolata/OFL.txt"),
    ),
    (
        "Nerd Fonts",
        include_str!("../../../assets/fonts/nerd-symbols/LICENSE.txt"),
    ),
    (
        "JetBrains Mono Nerd Font fallback",
        include_str!("../../../assets/fonts/nerd-symbols/OFL.txt"),
    ),
    (
        "Nerd Font component attribution",
        include_str!("../../../assets/fonts/nerd-symbols/THIRD_PARTY_NOTICES.md"),
    ),
];

struct RegisteredFonts {
    _licenses: &'static [(&'static str, &'static str)],
}
impl Global for RegisteredFonts {}

static FONT_GENERATION: AtomicU64 = AtomicU64::new(0);

pub(crate) fn font_generation() -> u64 {
    FONT_GENERATION.load(Ordering::Acquire)
}

struct RefreshedFontNames(Vec<String>);
impl Global for RefreshedFontNames {}

/// Snapshot the font collection only during Preferences initialization/refresh.
/// DirectWrite's platform collection can otherwise lag fonts installed while running.
pub fn refresh_font_names(window: &Window, cx: &mut App) -> Vec<String> {
    let mut names = window.text_system().all_font_names();
    #[cfg(target_os = "windows")]
    if let Ok(system_names) = windows_system_font_names() {
        names.extend(system_names);
    }
    names.sort_unstable();
    names.dedup();
    cx.set_global(RefreshedFontNames(names.clone()));
    names
}

pub(crate) fn all_terminal_font_names(window: &Window, cx: &App) -> Vec<String> {
    cx.try_global::<RefreshedFontNames>()
        .map(|names| names.0.clone())
        .unwrap_or_else(|| window.text_system().all_font_names())
}

#[cfg(target_os = "windows")]
fn windows_system_font_names() -> windows::core::Result<Vec<String>> {
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory,
    };
    // DirectWrite owns every COM reference. UTF-16 buffers include the terminating NUL.
    unsafe {
        let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let mut collection = None;
        factory.GetSystemFontCollection(&mut collection, true)?;
        let Some(collection) = collection else {
            return Ok(Vec::new());
        };
        let mut result = Vec::new();
        for index in 0..collection.GetFontFamilyCount() {
            let family = collection.GetFontFamily(index)?;
            let names = family.GetFamilyNames()?;
            for locale_index in 0..names.GetCount() {
                let length = names.GetStringLength(locale_index)? as usize;
                let mut buffer = vec![0u16; length + 1];
                names.GetString(locale_index, &mut buffer)?;
                result.push(String::from_utf16_lossy(&buffer[..length]));
            }
        }
        Ok(result)
    }
}

/// Refresh system registrations and invalidate terminal grids in all windows.
pub fn refresh_terminal_fonts(cx: &mut App) -> Result<(), String> {
    cx.text_system()
        .add_fonts(Vec::new())
        .map_err(|error| error.to_string())?;
    FONT_GENERATION.fetch_add(1, Ordering::Release);
    Ok(())
}

/// Register unmodified font files with this app, without installing system fonts.
pub fn register_terminal_fonts(cx: &mut App) {
    if cx.has_global::<RegisteredFonts>() {
        return;
    }
    let files: &[&'static [u8]] = &[
        include_bytes!("../../../assets/fonts/jetbrains-mono/JetBrainsMono-Regular.ttf"),
        include_bytes!("../../../assets/fonts/jetbrains-mono/JetBrainsMono-Bold.ttf"),
        include_bytes!("../../../assets/fonts/jetbrains-mono/JetBrainsMono-Italic.ttf"),
        include_bytes!("../../../assets/fonts/jetbrains-mono/JetBrainsMono-BoldItalic.ttf"),
        include_bytes!("../../../assets/fonts/fira-code/FiraCode-Regular.ttf"),
        include_bytes!("../../../assets/fonts/fira-code/FiraCode-Bold.ttf"),
        include_bytes!("../../../assets/fonts/hack/Hack-Regular.ttf"),
        include_bytes!("../../../assets/fonts/hack/Hack-Bold.ttf"),
        include_bytes!("../../../assets/fonts/hack/Hack-Italic.ttf"),
        include_bytes!("../../../assets/fonts/hack/Hack-BoldItalic.ttf"),
        include_bytes!("../../../assets/fonts/ibm-plex-mono/IBMPlexMono-Regular.ttf"),
        include_bytes!("../../../assets/fonts/ibm-plex-mono/IBMPlexMono-Bold.ttf"),
        include_bytes!("../../../assets/fonts/ibm-plex-mono/IBMPlexMono-Italic.ttf"),
        include_bytes!("../../../assets/fonts/ibm-plex-mono/IBMPlexMono-BoldItalic.ttf"),
        include_bytes!("../../../assets/fonts/source-code-pro/SourceCodePro-Regular.otf"),
        include_bytes!("../../../assets/fonts/source-code-pro/SourceCodePro-Bold.otf"),
        include_bytes!("../../../assets/fonts/source-code-pro/SourceCodePro-Italic.otf"),
        include_bytes!("../../../assets/fonts/source-code-pro/SourceCodePro-BoldItalic.otf"),
        include_bytes!("../../../assets/fonts/inconsolata/Inconsolata.ttf"),
        include_bytes!("../../../assets/fonts/nerd-symbols/JetBrainsMonoNerdFontMono-Regular.ttf"),
    ];
    match cx
        .text_system()
        .add_fonts(files.iter().map(|bytes| Cow::Borrowed(*bytes)).collect())
    {
        Ok(()) => {
            cx.set_global(RegisteredFonts {
                _licenses: &FONT_LICENSES,
            });
            FONT_GENERATION.fetch_add(1, Ordering::Release);
        }
        Err(error) => eprintln!("Pipit terminal fonts could not be registered: {error}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalFontInfo {
    pub family: String,
    pub bundled: bool,
}

/// Case-insensitive lookup and the same fallback order used by the grid.
pub fn resolve_terminal_font(requested: &str, available: &[String]) -> Option<String> {
    let find = |name: &str| {
        available
            .iter()
            .find(|family| family.eq_ignore_ascii_case(name))
            .cloned()
    };
    find(requested).or_else(|| {
        let platform = if cfg!(target_os = "windows") {
            [
                "Cascadia Mono",
                "Consolas",
                "Courier New",
                "DejaVu Sans Mono",
                "Noto Sans Mono",
                "Menlo",
            ]
        } else {
            [
                "Menlo",
                "SF Mono",
                "Monaco",
                "DejaVu Sans Mono",
                "Noto Sans Mono",
                "Courier New",
            ]
        };
        BUNDLED_FONT_FAMILIES
            .into_iter()
            .chain(platform)
            .find_map(find)
    })
}

/// Verify printable ASCII, rather than assuming a font is monospace from its name.
pub(crate) fn fixed_advance(
    family: &str,
    font_size: Pixels,
    bold: bool,
    italic: bool,
    window: &Window,
) -> Option<f32> {
    let mut face = font(family.to_owned());
    face.features = FontFeatures::disable_ligatures();
    face.weight = if bold {
        FontWeight::BOLD
    } else {
        FontWeight::NORMAL
    };
    face.style = if italic {
        FontStyle::Italic
    } else {
        FontStyle::Normal
    };
    let system = window.text_system();
    let id = system.resolve_font(&face);
    let width = f32::from(system.advance(id, font_size, 'M').ok()?.width);
    if !width.is_finite() || width <= 0.0 {
        return None;
    }
    // Reject proportional faces quickly before checking the entire alphabet.
    for character in "ilW0@ .-".chars().chain(' '..='~') {
        let advance = f32::from(system.advance(id, font_size, character).ok()?.width);
        if !advance.is_finite() || (advance - width).abs() > 0.01 {
            return None;
        }
    }
    Some(width)
}

pub fn terminal_font_catalog(window: &Window, cx: &App) -> Vec<TerminalFontInfo> {
    let mut names = all_terminal_font_names(window, cx);
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    let mut entries: Vec<_> = names
        .into_iter()
        .filter_map(|family| {
            if family.starts_with('.')
                || family.to_lowercase().contains("symbols nerd font")
                || family.eq_ignore_ascii_case(SYMBOL_FONT_FAMILY)
                || family.eq_ignore_ascii_case("JetBrainsMono NFM")
            {
                return None;
            }
            fixed_advance(&family, px(14.0), false, false, window)?;
            let bundled = BUNDLED_FONT_FAMILIES
                .iter()
                .any(|name| family.eq_ignore_ascii_case(name));
            Some(TerminalFontInfo { family, bundled })
        })
        .collect();
    entries.sort_by_key(|entry| {
        (
            BUNDLED_FONT_FAMILIES
                .iter()
                .position(|name| entry.family.eq_ignore_ascii_case(name))
                .unwrap_or(usize::MAX),
            entry.family.to_lowercase(),
        )
    });
    entries
}

pub(crate) fn font_for_private_use_glyph(family: &str, character: char, window: &Window) -> String {
    let private_use =
        matches!(character as u32, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD);
    if !private_use {
        return family.to_owned();
    }
    let system = window.text_system();
    let has_glyph = |name: &str| {
        system
            .advance(
                system.resolve_font(&font(name.to_owned())),
                px(14.0),
                character,
            )
            .is_ok()
    };
    if has_glyph(family) {
        return family.to_owned();
    }
    for fallback in [SYMBOL_FONT_FAMILY, "JetBrainsMono NFM"] {
        if has_glyph(fallback) {
            return fallback.to_owned();
        }
    }
    family.to_owned()
}

pub(crate) fn platform_font_fallbacks() -> Vec<String> {
    #[cfg(target_os = "macos")]
    let families = [
        SYMBOL_FONT_FAMILY,
        "Menlo",
        "PingFang SC",
        "Hiragino Sans GB",
        "Apple Color Emoji",
    ];
    #[cfg(target_os = "windows")]
    let families = [
        SYMBOL_FONT_FAMILY,
        "Consolas",
        "Microsoft YaHei UI",
        "SimSun",
        "Segoe UI Emoji",
    ];
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let families = [
        SYMBOL_FONT_FAMILY,
        "DejaVu Sans Mono",
        "Noto Sans Mono CJK SC",
        "Noto Sans CJK SC",
        "Noto Color Emoji",
    ];
    families.into_iter().map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::resolve_terminal_font;

    #[test]
    fn resolves_case_and_prefers_bundled_fallback() {
        let names = vec!["Menlo".into(), "JetBrains Mono".into(), "Hack".into()];
        assert_eq!(
            resolve_terminal_font("hack", &names).as_deref(),
            Some("Hack")
        );
        assert_eq!(
            resolve_terminal_font("missing", &names).as_deref(),
            Some("JetBrains Mono")
        );
        assert_eq!(resolve_terminal_font("missing", &[]), None);
    }
}
