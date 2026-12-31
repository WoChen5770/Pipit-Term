use std::path::{Path, PathBuf};

use pipit_core::{AppearanceMode, RgbColor, TerminalPalette, ThemeSpec, default_themes_dir};

pub(crate) const DARK_THEME_ID: &str = "abyss";
pub(crate) const GRAPHITE_THEME_ID: &str = "graphite";
pub(crate) const LIGHT_THEME_ID: &str = "cloud";
pub(crate) const DARK_TERMINAL_BG: u32 = 0x121417;
pub(crate) const LIGHT_TERMINAL_BG: u32 = 0xF9FAFC;

/// Resolve old built-in selections without changing their saved values.
fn legacy_theme_id(id: &str) -> &str {
    match id {
        "paper-light" | "apple-light" | "pipit-light" | "catppuccin-latte" => LIGHT_THEME_ID,
        "linen" | "pipit-linen" => "stone",
        "nord-frost" | "solar-dusk" => DARK_THEME_ID,
        "obsidian-aurora" | "pipit-obsidian" | "tokyo-night" | "catppuccin-mocha"
        | "gruvbox-dark" => GRAPHITE_THEME_ID,
        id => id,
    }
}

/// Compute the WCAG 2.1 relative luminance (`0.0..=1.0`) of an sRGB `0xRRGGBB` color.
pub fn relative_luminance(rgb: u32) -> f64 {
    fn channel(byte: u8) -> f64 {
        let s = f64::from(byte) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    let r = ((rgb >> 16) & 0xFF) as u8;
    let g = ((rgb >> 8) & 0xFF) as u8;
    let b = (rgb & 0xFF) as u8;
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// Compute the WCAG 2.1 contrast ratio (`1.0..=21.0`) between two `0xRRGGBB` colors.
pub fn contrast_ratio(fg: u32, bg: u32) -> f64 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Convenience helper computing WCAG contrast ratio directly from `RgbColor`.
pub fn contrast_ratio_rgb(fg: RgbColor, bg: RgbColor) -> f64 {
    contrast_ratio(fg.to_u32(), bg.to_u32())
}

/// Registry of built-in and imported UI + terminal color themes.
#[derive(Debug, Clone)]
pub struct ThemeRegistry {
    themes: Vec<ThemeSpec>,
    active_index: usize,
    custom_dir: Option<PathBuf>,
}

impl Default for ThemeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(clippy::too_many_arguments)]
fn make_theme(
    id: &str,
    name: &str,
    is_dark: bool,
    bg: u32,
    fg: u32,
    cursor: u32,
    sel: u32,
    search_match: u32,
    search_active: u32,
    ansi: [u32; 16],
) -> ThemeSpec {
    ThemeSpec {
        id: id.to_string(),
        name: name.to_string(),
        is_dark,
        ui: None,
        palette: TerminalPalette {
            background: RgbColor::from_hex(bg),
            foreground: RgbColor::from_hex(fg),
            cursor: RgbColor::from_hex(cursor),
            selection_bg: RgbColor::from_hex(sel),
            search_match_bg: RgbColor::from_hex(search_match),
            search_active_bg: RgbColor::from_hex(search_active),
            ansi: ansi.map(RgbColor::from_hex),
        },
    }
}

impl ThemeRegistry {
    pub fn new() -> Self {
        Self {
            themes: Self::builtin_themes(),
            // The gallery begins with the light pair; the default dark theme is Abyss.
            active_index: 3,
            custom_dir: None,
        }
    }

    /// Create a registry populated with all built-in curated themes.
    pub fn with_builtins() -> Self {
        Self::new()
    }

    /// Create a registry with built-in themes plus any `.json` or `.itermcolors` files
    /// found under `default_themes_dir()`.
    pub fn load_with_custom_dir() -> Self {
        let dir = default_themes_dir();
        let mut reg = Self::new();
        reg.custom_dir = Some(dir.clone());
        reg.load_custom_themes_from(&dir);
        reg
    }

    fn load_custom_themes_from(&mut self, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut loaded_count = 0usize;
        for entry in entries.flatten().take(MAX_CUSTOM_THEME_SCAN) {
            if loaded_count >= MAX_CUSTOM_THEMES {
                break;
            }
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let loaded = if ext.eq_ignore_ascii_case("json") {
                Self::import_json_file(&path).ok()
            } else if ext.eq_ignore_ascii_case("itermcolors") {
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Imported");
                read_bounded_theme_file(&path)
                    .ok()
                    .and_then(|b| Self::parse_itermcolors(stem, &b).ok())
            } else {
                None
            };
            if let Some(spec) = loaded {
                self.add_theme(spec);
                loaded_count += 1;
            }
        }
    }

    fn builtin_themes() -> Vec<ThemeSpec> {
        vec![
            make_theme(
                LIGHT_THEME_ID,
                "Cloud",
                false,
                LIGHT_TERMINAL_BG,
                0x1A212D,
                0x1C66BE,
                0xE1EEFC,
                0xFCEAB8,
                0xF9C99E,
                [
                    0x1C2330, 0xC42E48, 0x157750, 0x9A5B09, 0x1C66BE, 0x7944B8, 0x0C7488, 0x8692A3,
                    0x606D80, 0xD83A55, 0x1C8B5F, 0xAE680D, 0x2978D6, 0x8F56D2, 0x1289A0, 0x505D70,
                ],
            ),
            make_theme(
                "stone",
                "Stone",
                false,
                0xFAFAF9,
                0x1E1D1B,
                0x423F3B,
                0xE2DFD9,
                0xF9E8B5,
                0xF5C79C,
                [
                    0x21201E, 0xBE2F42, 0x1B724C, 0x965B0C, 0x275E9E, 0x7947A8, 0x13717E, 0x8C8982,
                    0x65625C, 0xD23D50, 0x24875B, 0xAA6911, 0x3471B8, 0x8F59C2, 0x1A8694, 0x54514C,
                ],
            ),
            make_theme(
                GRAPHITE_THEME_ID,
                "Graphite",
                true,
                DARK_TERMINAL_BG,
                0xE4E7EC,
                0x79A7FF,
                0x263B59,
                0x584923,
                0x874B28,
                [
                    0x424750, 0xF1848C, 0x81CE9C, 0xE9BA76, 0x79A7FF, 0xC6A2EE, 0x74CBD4, 0xC7CED8,
                    0x87909F, 0xFF9AA3, 0x9BE6AF, 0xFFD396, 0x9EC2FF, 0xDAB5FF, 0x9FE5ED, 0xE4E7EC,
                ],
            ),
            make_theme(
                DARK_THEME_ID,
                "Abyss",
                true,
                0x0D1720,
                0xDCE8EF,
                0x5DD6C0,
                0x1D4145,
                0x4C431F,
                0x85482D,
                [
                    0x354C5E, 0xF18E82, 0x94D89B, 0xEBC586, 0x8DBCF6, 0xB9A5EF, 0x5DD6C0, 0xBED2DE,
                    0x819BAC, 0xFFA496, 0xACECB3, 0xFFDA9B, 0xABCEFF, 0xD5C2FF, 0x89EDDB, 0xDCE8EF,
                ],
            ),
        ]
    }

    /// Exact custom-ID replacements retain their own projection, even at a built-in ID.
    pub(crate) fn is_builtin(theme: &ThemeSpec) -> bool {
        Self::builtin_themes()
            .iter()
            .any(|builtin| builtin == theme)
    }

    pub fn active(&self) -> &ThemeSpec {
        &self.themes[self.active_index]
    }

    pub fn list(&self) -> &[ThemeSpec] {
        &self.themes
    }

    pub fn find_by_id(&self, id: &str) -> Option<&ThemeSpec> {
        self.index_by_id(id).map(|index| &self.themes[index])
    }

    fn index_by_id(&self, id: &str) -> Option<usize> {
        // An imported theme with the exact requested ID always wins over aliases.
        self.themes
            .iter()
            .position(|theme| theme.id == id)
            .or_else(|| {
                let alias = legacy_theme_id(id);
                self.themes.iter().position(|theme| theme.id == alias)
            })
    }

    pub fn select_by_id(&mut self, id: &str) -> Option<&ThemeSpec> {
        let idx = self.index_by_id(id)?;
        self.active_index = idx;
        Some(&self.themes[idx])
    }

    pub(crate) fn paired_theme_id(&self, id: &str, is_dark: bool) -> &str {
        self.find_by_id(id)
            .filter(|theme| theme.is_dark == is_dark)
            .map_or(
                if is_dark {
                    DARK_THEME_ID
                } else {
                    LIGHT_THEME_ID
                },
                |theme| theme.id.as_str(),
            )
    }

    /// Resolve and activate the paired theme for `(mode, dark_id, light_id, system_is_dark)`.
    pub fn resolve_active_theme(
        &mut self,
        mode: AppearanceMode,
        dark_id: &str,
        light_id: &str,
        system_is_dark: bool,
    ) -> &ThemeSpec {
        let use_dark = match mode {
            AppearanceMode::Dark => true,
            AppearanceMode::Light => false,
            AppearanceMode::System => system_is_dark,
        };
        let target_id = self.paired_theme_id(if use_dark { dark_id } else { light_id }, use_dark);
        if let Some(idx) = self.themes.iter().position(|t| t.id == target_id) {
            self.active_index = idx;
        } else if let Some(idx) = self.themes.iter().position(|t| t.is_dark == use_dark) {
            self.active_index = idx;
        }
        &self.themes[self.active_index]
    }

    pub fn cycle_next(&mut self) -> &ThemeSpec {
        self.active_index = (self.active_index + 1) % self.themes.len();
        self.active()
    }

    pub fn add_theme(&mut self, spec: ThemeSpec) {
        if let Some(existing) = self.themes.iter_mut().find(|t| t.id == spec.id) {
            *existing = spec;
        } else {
            self.themes.push(spec);
        }
    }

    /// Import a `.json` or `.itermcolors` file, persist a copy into `~/.config/pipit/themes/`, and register it.
    pub fn import_and_save_file(&mut self, path: &Path) -> Result<ThemeSpec, String> {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let spec = if ext.eq_ignore_ascii_case("itermcolors") {
            let bytes = read_bounded_theme_file(path)?;
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Custom Theme");
            Self::parse_itermcolors(stem, &bytes)?
        } else {
            Self::import_json_file(path)?
        };

        self.save_custom_theme(spec)
    }

    pub fn save_custom_theme(&mut self, spec: ThemeSpec) -> Result<ThemeSpec, String> {
        use std::io::Write as _;
        if spec.id.is_empty()
            || spec.id.len() > 120
            || !spec
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
        {
            return Err("Invalid theme ID".into());
        }
        let dir = self.custom_dir.clone().unwrap_or_else(default_themes_dir);
        std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        let mut output =
            tempfile::NamedTempFile::new_in(&dir).map_err(|error| error.to_string())?;
        serde_json::to_writer_pretty(&mut output, &spec).map_err(|error| error.to_string())?;
        output.flush().map_err(|error| error.to_string())?;
        output
            .persist(dir.join(format!("{}.json", spec.id)))
            .map_err(|error| error.error.to_string())?;
        self.add_theme(spec.clone());
        Ok(spec)
    }

    /// Parse an iTerm2 `.itermcolors` XML plist file into a `ThemeSpec`.
    pub fn parse_itermcolors(
        name: impl Into<String>,
        xml_bytes: &[u8],
    ) -> Result<ThemeSpec, String> {
        let value: plist::Value = plist::from_bytes(xml_bytes).map_err(|e| e.to_string())?;
        let dict = value
            .as_dictionary()
            .ok_or_else(|| "expected root plist dictionary".to_string())?;

        let read_color = |key: &str, fallback: RgbColor| -> RgbColor {
            let Some(entry) = dict.get(key).and_then(|v| v.as_dictionary()) else {
                return fallback;
            };
            let comp = |c: &str| -> u8 {
                entry
                    .get(c)
                    .and_then(|v| v.as_real())
                    .map(|f| (f.clamp(0.0, 1.0) * 255.0).round() as u8)
                    .unwrap_or(0)
            };
            RgbColor::new(
                comp("Red Component"),
                comp("Green Component"),
                comp("Blue Component"),
            )
        };

        let def = TerminalPalette::default();
        let bg = read_color("Background Color", def.background);
        let fg = read_color("Foreground Color", def.foreground);
        let cursor = read_color("Cursor Color", def.cursor);
        let selection_bg = read_color("Selection Color", def.selection_bg);
        let mut ansi = def.ansi;
        for (i, slot) in ansi.iter_mut().enumerate() {
            *slot = read_color(&format!("Ansi {i} Color"), *slot);
        }

        // WCAG relative luminance check to determine dark vs light UI chrome.
        let is_dark = relative_luminance(bg.to_u32()) < 0.179;
        let (search_match_bg, search_active_bg) = if is_dark {
            (def.search_match_bg, def.search_active_bg)
        } else {
            (RgbColor::from_hex(0xFCEAB8), RgbColor::from_hex(0xF9C99E))
        };
        let name_s = name.into();
        Ok(ThemeSpec {
            ui: None,
            id: sanitize_theme_id(&name_s),
            name: name_s,
            is_dark,
            palette: TerminalPalette {
                background: bg,
                foreground: fg,
                cursor,
                selection_bg,
                search_match_bg,
                search_active_bg,
                ansi,
            },
        })
    }

    pub fn import_json_file(path: &Path) -> Result<ThemeSpec, String> {
        let bytes = read_bounded_theme_file(path)?;
        let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
        let spec: ThemeSpec = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        validate_theme_spec(&spec)?;
        Ok(spec)
    }
}

const MAX_THEME_FILE_BYTES: u64 = 1024 * 1024;
const MAX_CUSTOM_THEMES: usize = 64;
const MAX_CUSTOM_THEME_SCAN: usize = 256;

fn validate_theme_spec(spec: &ThemeSpec) -> Result<(), String> {
    if spec.id.is_empty()
        || spec.id.len() > 120
        || !spec
            .id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    {
        return Err("Invalid theme ID".to_string());
    }
    if spec.name.trim().is_empty()
        || spec.name.chars().count() > 120
        || spec.name.chars().any(|c| c.is_control())
    {
        return Err("Invalid theme name".to_string());
    }
    Ok(())
}

fn read_bounded_theme_file(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if meta.len() > MAX_THEME_FILE_BYTES {
        return Err("Theme file exceeds 1 MiB limit".to_string());
    }
    let mut bytes = Vec::new();
    file.take(MAX_THEME_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_THEME_FILE_BYTES {
        return Err("Theme file exceeds 1 MiB limit".to_string());
    }
    Ok(bytes)
}

fn sanitize_theme_id(name: &str) -> String {
    let mut id = String::with_capacity(name.len().min(120));
    let mut last_dash = false;
    for ch in name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' {
            id.push(lower);
            last_dash = false;
        } else if !last_dash && !id.is_empty() {
            id.push('-');
            last_dash = true;
        }
        if id.len() >= 120 {
            break;
        }
    }
    let trimmed = id.trim_matches('-');
    if trimmed.is_empty() {
        "custom-theme".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_has_exactly_four_themes_and_dark_default() {
        let mut reg = ThemeRegistry::new();
        let ids: Vec<&str> = reg.list().iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            ids,
            [LIGHT_THEME_ID, "stone", GRAPHITE_THEME_ID, DARK_THEME_ID]
        );
        assert_eq!(reg.active().id, DARK_THEME_ID);

        for (id, bg, fg, cursor) in [
            (LIGHT_THEME_ID, 0xF9FAFC, 0x1A212D, 0x1C66BE),
            ("stone", 0xFAFAF9, 0x1E1D1B, 0x423F3B),
            (GRAPHITE_THEME_ID, 0x121417, 0xE4E7EC, 0x79A7FF),
            (DARK_THEME_ID, 0x0D1720, 0xDCE8EF, 0x5DD6C0),
        ] {
            let palette = &reg.find_by_id(id).unwrap().palette;
            assert_eq!(palette.background.to_u32(), bg);
            assert_eq!(palette.foreground.to_u32(), fg);
            assert_eq!(palette.cursor.to_u32(), cursor);
        }

        assert_eq!(reg.cycle_next().id, LIGHT_THEME_ID);
        assert_eq!(reg.cycle_next().id, "stone");
    }

    #[test]
    fn legacy_ids_resolve_in_lookup_selection_and_pairing() {
        let mut reg = ThemeRegistry::new();
        for (ids, expected, is_dark) in [
            (
                &[
                    "paper-light",
                    "apple-light",
                    "pipit-light",
                    "catppuccin-latte",
                ][..],
                LIGHT_THEME_ID,
                false,
            ),
            (&["linen", "pipit-linen"][..], "stone", false),
            (&["nord-frost", "solar-dusk"][..], DARK_THEME_ID, true),
            (
                &[
                    "obsidian-aurora",
                    "pipit-obsidian",
                    "tokyo-night",
                    "catppuccin-mocha",
                    "gruvbox-dark",
                ][..],
                GRAPHITE_THEME_ID,
                true,
            ),
        ] {
            for id in ids {
                assert_eq!(reg.find_by_id(id).unwrap().id, expected);
                assert_eq!(reg.select_by_id(id).unwrap().id, expected);
                assert_eq!(reg.paired_theme_id(id, is_dark), expected);
                assert_eq!(
                    reg.paired_theme_id(id, !is_dark),
                    if is_dark {
                        LIGHT_THEME_ID
                    } else {
                        DARK_THEME_ID
                    },
                );
            }
        }
        for (id, expected) in [
            ("pipit-obsidian", GRAPHITE_THEME_ID),
            ("tokyo-night", GRAPHITE_THEME_ID),
            ("catppuccin-mocha", GRAPHITE_THEME_ID),
            ("missing", DARK_THEME_ID),
        ] {
            let dark = reg.resolve_active_theme(AppearanceMode::System, id, "pipit-light", true);
            assert_eq!(dark.id, expected);
        }
        for id in ["pipit-light", "catppuccin-latte", "missing"] {
            let light =
                reg.resolve_active_theme(AppearanceMode::System, "pipit-obsidian", id, false);
            assert_eq!(light.id, LIGHT_THEME_ID);
        }

        let dark =
            reg.resolve_active_theme(AppearanceMode::Dark, "gruvbox-dark", "apple-light", false);
        assert_eq!(dark.id, GRAPHITE_THEME_ID);
        let light =
            reg.resolve_active_theme(AppearanceMode::Light, "gruvbox-dark", "apple-light", true);
        assert_eq!(light.id, LIGHT_THEME_ID);
        let wrong_polarity =
            reg.resolve_active_theme(AppearanceMode::Light, "gruvbox-dark", "gruvbox-dark", true);
        assert_eq!(wrong_polarity.id, LIGHT_THEME_ID);
        assert!(reg.find_by_id("missing").is_none());
        assert!(reg.select_by_id("missing").is_none());
        assert_eq!(reg.list().len(), 4);
    }

    #[test]
    fn custom_exact_ids_win_without_rewriting_saved_files() {
        let directory = tempfile::tempdir().unwrap();
        let mut registry = ThemeRegistry::new();
        for id in ["nord-frost", LIGHT_THEME_ID, "my-custom-theme"] {
            let mut theme = registry.active().clone();
            theme.id = id.into();
            theme.name = format!("Custom {id}");
            let file = directory.path().join(format!("{id}.json"));
            let bytes = serde_json::to_vec(&theme).unwrap();
            std::fs::write(&file, &bytes).unwrap();
            registry.load_custom_themes_from(directory.path());
            assert_eq!(registry.find_by_id(id).unwrap(), &theme);
            assert_eq!(registry.select_by_id(id).unwrap(), &theme);
            assert_eq!(registry.paired_theme_id(id, true), id);
            assert!(!ThemeRegistry::is_builtin(&theme));
            assert_eq!(std::fs::read(&file).unwrap(), bytes);
        }
        assert_eq!(registry.list().len(), 6);
        // A wrong-polarity exact custom match follows the existing polarity fallback.
        assert_eq!(
            registry.paired_theme_id("nord-frost", false),
            LIGHT_THEME_ID
        );
        assert_eq!(
            registry.find_by_id("paper-light").unwrap().name,
            "Custom cloud"
        );
    }

    #[test]
    fn saved_custom_theme_remains_selectable() {
        let directory = tempfile::tempdir().unwrap();
        let mut registry = ThemeRegistry::new();
        let mut theme = registry.active().clone();
        theme.id = "custom-previously-saved".into();
        theme.palette.background = RgbColor::from_hex(0x777777);
        theme.palette.foreground = RgbColor::from_hex(0x787878);

        let file =
            std::fs::File::create(directory.path().join("custom-previously-saved.json")).unwrap();
        serde_json::to_writer(file, &theme).unwrap();
        registry.load_custom_themes_from(directory.path());
        let active =
            registry.resolve_active_theme(AppearanceMode::Dark, &theme.id, LIGHT_THEME_ID, true);
        assert_eq!(active, &theme);
    }

    #[test]
    fn import_edit_restart_and_system_pairing_preserve_saved_settings() {
        let directory = tempfile::tempdir().unwrap();
        let custom_dir = directory.path().join("themes");
        let mut registry = ThemeRegistry::new();
        registry.custom_dir = Some(custom_dir.clone());
        let mut custom = registry.active().clone();
        custom.id = "round-trip-custom".into();
        custom.name = "User theme".into();
        let source = directory.path().join("exported-theme.json");
        std::fs::write(&source, serde_json::to_vec_pretty(&custom).unwrap()).unwrap();
        assert_eq!(registry.import_and_save_file(&source).unwrap(), custom);
        custom.name = "Edited user theme".into();
        custom.palette.cursor = RgbColor::from_hex(0xFBBF24);
        assert_eq!(registry.save_custom_theme(custom.clone()).unwrap(), custom);

        let settings_path = directory.path().join("settings.json");
        let settings_store = pipit_core::SettingsStore::open(&settings_path);
        settings_store
            .update(|s| {
                s.appearance_mode = AppearanceMode::System;
                s.dark_theme_id = custom.id.clone();
                s.light_theme_id = "apple-light".into();
            })
            .unwrap();
        let before = std::fs::read(&settings_path).unwrap();
        let before_theme = std::fs::read(custom_dir.join("round-trip-custom.json")).unwrap();
        let saved = settings_store.snapshot();
        drop(settings_store);
        let restarted_store = pipit_core::SettingsStore::open(&settings_path);
        let restored = restarted_store.snapshot();
        assert_eq!(restored.appearance_mode, saved.appearance_mode);
        assert_eq!(restored.dark_theme_id, saved.dark_theme_id);
        assert_eq!(restored.light_theme_id, saved.light_theme_id);
        let mut restarted_registry = ThemeRegistry::new();
        restarted_registry.load_custom_themes_from(&custom_dir);
        assert_eq!(restarted_registry.list().len(), 5);
        for (mode, system_is_dark, expected) in [
            (AppearanceMode::System, true, custom.id.as_str()),
            (AppearanceMode::System, false, LIGHT_THEME_ID),
            (AppearanceMode::Dark, false, custom.id.as_str()),
            (AppearanceMode::Light, true, LIGHT_THEME_ID),
        ] {
            assert_eq!(
                restarted_registry
                    .resolve_active_theme(
                        mode,
                        &restored.dark_theme_id,
                        &restored.light_theme_id,
                        system_is_dark
                    )
                    .id,
                expected
            );
        }
        assert_eq!(restarted_registry.find_by_id(&custom.id).unwrap(), &custom);
        assert_eq!(std::fs::read(&settings_path).unwrap(), before);
        assert_eq!(
            std::fs::read(custom_dir.join("round-trip-custom.json")).unwrap(),
            before_theme
        );
    }

    #[test]
    fn parses_itermcolors_plist_correctly() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Background Color</key>
  <dict>
    <key>Red Component</key><real>0.0</real>
    <key>Green Component</key><real>0.0</real>
    <key>Blue Component</key><real>0.0</real>
  </dict>
  <key>Foreground Color</key>
  <dict>
    <key>Red Component</key><real>1.0</real>
    <key>Green Component</key><real>1.0</real>
    <key>Blue Component</key><real>1.0</real>
  </dict>
</dict>
</plist>"#;
        let theme = ThemeRegistry::parse_itermcolors("Midnight", xml.as_bytes()).unwrap();
        assert!(theme.is_dark);
        assert_eq!(theme.palette.background, RgbColor::new(0, 0, 0));
        assert_eq!(theme.palette.foreground, RgbColor::new(255, 255, 255));
    }

    #[test]
    fn contrast_ratio_handles_identical_and_extreme_pairs() {
        assert!((contrast_ratio(0xFAFAFA, 0xFAFAFA) - 1.0).abs() < 1e-6);
        assert!((contrast_ratio(0xFFFFFF, 0x000000) - 21.0).abs() < 1e-3);
        assert!(contrast_ratio(0x1E293B, 0xFAFAFA) > 10.0);
    }

    #[test]
    fn all_builtin_themes_meet_wcag_foreground_and_ansi_contrast_floors() {
        let reg = ThemeRegistry::with_builtins();
        for theme in reg.list() {
            let bg = theme.palette.background;
            let fg_ratio = contrast_ratio_rgb(theme.palette.foreground, bg);
            assert!(
                fg_ratio >= 10.0,
                "theme '{}' foreground {:?} on {:?} has contrast {:.2} < 10.0",
                theme.id,
                theme.palette.foreground,
                bg,
                fg_ratio
            );

            let cursor_ratio = contrast_ratio_rgb(theme.palette.cursor, bg);
            assert!(
                cursor_ratio >= 2.5,
                "theme '{}' cursor {:?} on {:?} has contrast {:.2} < 2.5",
                theme.id,
                theme.palette.cursor,
                bg,
                cursor_ratio
            );

            let highlights = [
                theme.palette.selection_bg,
                theme.palette.search_match_bg,
                theme.palette.search_active_bg,
            ];
            for highlight in highlights {
                assert!(contrast_ratio_rgb(theme.palette.foreground, highlight) >= 4.5);
                assert!(contrast_ratio_rgb(highlight, bg) >= 1.1);
            }
            assert_ne!(highlights[0], highlights[1]);
            assert_ne!(highlights[0], highlights[2]);
            assert_ne!(highlights[1], highlights[2]);
            assert!(contrast_ratio_rgb(highlights[1], highlights[2]) >= 1.1);

            for (idx, color) in theme.palette.ansi.iter().enumerate() {
                let ratio = contrast_ratio_rgb(*color, bg);
                let min_ratio = if matches!(idx, 0 | 7 | 8 | 15) {
                    1.8
                } else {
                    3.0
                };
                assert!(
                    ratio >= min_ratio,
                    "theme '{}' ansi[{}] {:?} on {:?} has contrast {:.2} < {:.1}",
                    theme.id,
                    idx,
                    color,
                    bg,
                    ratio,
                    min_ratio
                );
            }
        }
    }
}
