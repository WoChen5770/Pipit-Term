use pipit_core::{HighlightRule, RgbColor};
use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};

use crate::snapshot::RenderCell;

const REGEX_SIZE_LIMIT: usize = 2 * 1024 * 1024;
const MIN_HIGHLIGHT_CONTRAST: f32 = 4.5;

/// Return a highlight foreground that preserves the selected hue as closely as
/// possible while reaching WCAG AA contrast against the terminal cell background.
pub fn readable_highlight_fg(fg: RgbColor, bg: RgbColor) -> RgbColor {
    if contrast_ratio(fg, bg) >= MIN_HIGHLIGHT_CONTRAST {
        return fg;
    }
    let black = RgbColor::new(0, 0, 0);
    let white = RgbColor::new(255, 255, 255);
    let target = if contrast_ratio(black, bg) >= contrast_ratio(white, bg) {
        black
    } else {
        white
    };
    for step in 1..=40 {
        let candidate = mix(fg, target, step as f32 / 40.0);
        if contrast_ratio(candidate, bg) >= MIN_HIGHLIGHT_CONTRAST {
            return candidate;
        }
    }
    target
}

fn mix(from: RgbColor, to: RgbColor, amount: f32) -> RgbColor {
    let channel = |start: u8, end: u8| {
        (f32::from(start) + (f32::from(end) - f32::from(start)) * amount).round() as u8
    };
    RgbColor::new(
        channel(from.r, to.r),
        channel(from.g, to.g),
        channel(from.b, to.b),
    )
}

fn contrast_ratio(a: RgbColor, b: RgbColor) -> f32 {
    let (a, b) = (relative_luminance(a), relative_luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn relative_luminance(color: RgbColor) -> f32 {
    let linear = |channel: u8| {
        let value = f32::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

/// Compiled keyword highlighting matcher operating solely on visible `RenderSnapshot` rows
/// without mutating underlying `alacritty_terminal` grid cells or plain-text copy output.
pub struct HighlightMatcher {
    rules: Vec<HighlightRule>,
    set: RegexSet,
    compiled: Vec<Regex>,
    has_highlight_capture: Vec<bool>,
}

impl HighlightMatcher {
    /// Compile enabled highlight rules with bounded regex NFA/DFA size limits.
    pub fn compile(rules: Vec<HighlightRule>) -> Result<Self, String> {
        let enabled: Vec<HighlightRule> = rules.into_iter().filter(|r| r.enabled).collect();
        let patterns: Vec<&str> = enabled.iter().map(|r| r.pattern.as_str()).collect();

        let set = RegexSetBuilder::new(&patterns)
            .size_limit(REGEX_SIZE_LIMIT)
            .build()
            .map_err(|e| format!("invalid highlight regex: {e}"))?;

        let mut compiled = Vec::with_capacity(enabled.len());
        let mut has_highlight_capture = Vec::with_capacity(enabled.len());
        for rule in &enabled {
            let re = RegexBuilder::new(&rule.pattern)
                .size_limit(REGEX_SIZE_LIMIT)
                .build()
                .map_err(|e| format!("invalid regex '{}': {e}", rule.name))?;
            has_highlight_capture.push(re.capture_names().any(|name| name == Some("highlight")));
            compiled.push(re);
        }

        Ok(Self {
            rules: enabled,
            set,
            compiled,
            has_highlight_capture,
        })
    }

    /// Apply highlight color/style overlays onto a single copied viewport row.
    /// Earlier rules in the list take priority on overlapping spans.
    pub fn apply_to_row(&self, row_cells: &mut [RenderCell]) {
        if self.rules.is_empty() || row_cells.is_empty() {
            return;
        }
        let mut row_text = String::with_capacity(row_cells.len());
        let mut byte_to_col = Vec::with_capacity(row_cells.len());
        let mut matched_indices = Vec::new();
        let mut cached_fg = None;
        self.apply_to_row_with_scratch(
            row_cells,
            &mut row_text,
            &mut byte_to_col,
            &mut matched_indices,
            &mut cached_fg,
        );
    }

    /// Apply highlight color/style overlays onto all visible viewport rows while
    /// reusing scratch buffers across rows.
    pub fn apply_to_rows(&self, rows: &mut [Vec<RenderCell>]) {
        if self.rules.is_empty() || rows.is_empty() {
            return;
        }
        let cap = rows.first().map_or(0, Vec::len);
        let mut row_text = String::with_capacity(cap);
        let mut byte_to_col = Vec::with_capacity(cap);
        let mut matched_indices = Vec::with_capacity(self.rules.len());
        let mut cached_fg = None;
        for row in rows {
            if !row.is_empty() {
                self.apply_to_row_with_scratch(
                    row,
                    &mut row_text,
                    &mut byte_to_col,
                    &mut matched_indices,
                    &mut cached_fg,
                );
            }
        }
    }

    fn apply_to_row_with_scratch(
        &self,
        row_cells: &mut [RenderCell],
        row_text: &mut String,
        byte_to_col: &mut Vec<usize>,
        matched_indices: &mut Vec<usize>,
        cached_fg: &mut Option<(RgbColor, RgbColor, RgbColor)>,
    ) {
        row_text.clear();
        byte_to_col.clear();
        for (col, cell) in row_cells.iter().enumerate() {
            if cell.flags.wide_char_spacer {
                continue;
            }
            let start = row_text.len();
            row_text.push(cell.c);
            for _ in start..row_text.len() {
                byte_to_col.push(col);
            }
        }

        let matches = self.set.matches(row_text.as_str());
        if !matches.matched_any() {
            return;
        }

        // Apply in reverse order so earlier rules win on overlapping columns.
        matched_indices.clear();
        matched_indices.extend(matches.into_iter());
        for &idx in matched_indices.iter().rev() {
            let rule = &self.rules[idx];
            let re = &self.compiled[idx];
            let mut apply_match = |m: regex::Match<'_>| {
                if m.start() < byte_to_col.len() && m.end() > m.start() {
                    let start_col = byte_to_col[m.start()];
                    let mut end_col = byte_to_col[(m.end() - 1).min(byte_to_col.len() - 1)];
                    if row_cells[end_col].flags.wide_char
                        && end_col + 1 < row_cells.len()
                        && row_cells[end_col + 1].flags.wide_char_spacer
                    {
                        end_col += 1;
                    }
                    for cell in &mut row_cells[start_col..=end_col] {
                        if let Some(bg) = rule.bg {
                            cell.bg = bg;
                            if rule.fg.is_none() {
                                let key = (cell.fg, cell.bg);
                                cell.fg = match *cached_fg {
                                    Some((k_fg, k_bg, resolved)) if (k_fg, k_bg) == key => resolved,
                                    _ => {
                                        let resolved = readable_highlight_fg(cell.fg, cell.bg);
                                        *cached_fg = Some((key.0, key.1, resolved));
                                        resolved
                                    }
                                };
                            }
                        }
                        if let Some(fg) = rule.fg {
                            let key = (fg, cell.bg);
                            cell.fg = match *cached_fg {
                                Some((k_fg, k_bg, resolved)) if (k_fg, k_bg) == key => resolved,
                                _ => {
                                    let resolved = readable_highlight_fg(fg, cell.bg);
                                    *cached_fg = Some((key.0, key.1, resolved));
                                    resolved
                                }
                            };
                        }
                        if rule.bold {
                            cell.flags.bold = true;
                        }
                        if rule.underline {
                            cell.flags.underline = true;
                        }
                    }
                }
            };
            if self.has_highlight_capture[idx] {
                for captures in re.captures_iter(row_text.as_str()) {
                    if let Some(span) = captures.name("highlight") {
                        apply_match(span);
                    }
                }
            } else {
                for span in re.find_iter(row_text.as_str()) {
                    apply_match(span);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pipit_core::{HighlightRuleSet, TerminalPalette, TerminalSize};
    use uuid::Uuid;

    use super::*;
    use crate::engine::TerminalEngine;
    use crate::snapshot::{GridPoint, SelectionKind, SelectionRange};

    fn render_with_rules(
        input: &str,
        rules: Vec<HighlightRule>,
    ) -> (
        Vec<crate::snapshot::RenderCell>,
        Vec<crate::snapshot::RenderCell>,
    ) {
        let cols = u16::try_from(input.chars().count().saturating_add(8)).unwrap();
        let engine =
            TerminalEngine::new(TerminalSize::new(cols, 1), 100, TerminalPalette::default());
        engine.feed_bytes(input.as_bytes());
        let mut snapshot = engine.snapshot(true);
        let before = snapshot.cells[0].clone();
        HighlightMatcher::compile(rules)
            .unwrap()
            .apply_to_row(&mut snapshot.cells[0]);
        (before, snapshot.cells[0].clone())
    }

    fn rule_by_name<'a>(preset: &'a HighlightRuleSet, name: &str) -> &'a HighlightRule {
        preset.rules.iter().find(|rule| rule.name == name).unwrap()
    }

    fn range_changed(input: &str, needle: &str, occurrence: usize, rule: &HighlightRule) -> bool {
        let Some((start, _)) = input.match_indices(needle).nth(occurrence) else {
            return false;
        };
        let (before, after) = render_with_rules(input, vec![rule.clone()]);
        before[start..start + needle.len()]
            .iter()
            .zip(&after[start..start + needle.len()])
            .all(|(before, after)| before != after)
    }

    fn assert_rule_highlights(input: &str, needle: &str, occurrence: usize, rule: &HighlightRule) {
        assert!(
            range_changed(input, needle, occurrence, rule),
            "rule '{}' should highlight occurrence {occurrence} of '{needle}' in '{input}'",
            rule.name
        );
    }

    #[test]
    fn highlight_matcher_overlays_snapshot_without_altering_copy_text() {
        let preset = HighlightRuleSet::default_logs_and_ops();
        let error_fg = preset.rules[0].fg.unwrap();
        let matcher = HighlightMatcher::compile(preset.rules).unwrap();

        let engine =
            TerminalEngine::new(TerminalSize::new(80, 10), 100, TerminalPalette::default());
        engine.feed_bytes(b"2026-12-06 ERROR failed connecting to 10.0.1.5");

        let mut snap = engine.snapshot(true);
        let original_bg = snap.cells[0][11].bg;
        matcher.apply_to_row(&mut snap.cells[0]);

        // "ERROR" starts at col 11 -> refined burgundy foreground, without a fill.
        assert_eq!(
            snap.cells[0][11].fg,
            readable_highlight_fg(error_fg, original_bg)
        );
        assert_eq!(snap.cells[0][11].bg, original_bg);
        assert!(snap.cells[0][11].flags.bold);

        // Plain-text selection from engine remains completely unaltered
        engine.set_selection(Some(SelectionRange {
            start: GridPoint { line: 0, col: 0 },
            end: GridPoint { line: 0, col: 45 },
            kind: SelectionKind::Character,
        }));
        assert_eq!(
            engine.selected_text().as_deref(),
            Some("2026-12-06 ERROR failed connecting to 10.0.1.5")
        );
    }

    #[test]
    fn built_in_rules_cover_operational_signals_and_addresses() {
        let preset = HighlightRuleSet::default_logs_and_ops();
        assert_eq!(preset.rules.len(), 8);
        let cases = [
            ("Error / Fatal", "eRrOr", "eRrOr", 0),
            ("Warning", "wArNiNg", "wArNiNg", 0),
            ("Success / OK", "pAsSeD", "pAsSeD", 0),
            ("Log Level", "iNfO", "iNfO", 0),
            ("Network Failure", "Connection tiMeD oUt", "tiMeD oUt", 0),
            (
                "Authentication / Permission",
                "Permission DeNiEd",
                "Permission DeNiEd",
                0,
            ),
            ("HTTP Error Status", "HTTP/1.1 404 and bare 404", "404", 0),
            ("HTTP Error Status", "status=503 and bare 503", "503", 0),
            ("Network Address / URL", "10.0.1.5", "10.0.1.5", 0),
            (
                "Network Address / URL",
                "peer 2001:db8::8a2e:370:7334",
                "2001:db8::8a2e:370:7334",
                0,
            ),
            ("Network Address / URL", "loopback ::1", "::1", 0),
            (
                "Network Address / URL",
                "host db-1.example.com ready",
                "db-1.example.com",
                0,
            ),
            (
                "Network Address / URL",
                "https://api.example.com:8443/v1/status?ok=true",
                "https://api.example.com:8443/v1/status?ok=true",
                0,
            ),
        ];

        for (name, input, needle, occurrence) in cases {
            assert_rule_highlights(input, needle, occurrence, rule_by_name(&preset, name));
        }
        assert!(!range_changed(
            "HTTP returned bare 404",
            "404",
            0,
            rule_by_name(&preset, "HTTP Error Status")
        ));
        assert!(!range_changed(
            "unrelated value 503",
            "503",
            0,
            rule_by_name(&preset, "HTTP Error Status")
        ));
    }

    #[test]
    fn network_rule_ignores_file_paths_without_highlighting_suffixes() {
        let preset = HighlightRuleSet::default_logs_and_ops();
        let rule = rule_by_name(&preset, "Network Address / URL");
        for input in [
            "cp /home/yx_dev/20261224/new/order-center.jar",
            "cp ./new/order-center.jar ../backup/order-center.jar",
            "cat /etc/service.d/app.example.com.conf",
            r"copy C:\apps\order-center.jar D:\backup\order-center.jar",
            r"copy \\server\share\order-center.jar .",
            "cat /tmp/10.0.1.5/config.json",
        ] {
            let (before, after) = render_with_rules(input, vec![rule.clone()]);
            assert_eq!(
                before, after,
                "file path should not be highlighted: {input}"
            );
        }
    }

    #[test]
    fn network_rule_styles_addresses_but_not_their_context() {
        let preset = HighlightRuleSet::default_logs_and_ops();
        let rule = rule_by_name(&preset, "Network Address / URL");
        let input = "(db-1.example.com) 10.0.1.5 ::1 https://api.example.com/order-center.jar";
        for address in [
            "db-1.example.com",
            "10.0.1.5",
            "::1",
            "https://api.example.com/order-center.jar",
        ] {
            assert_rule_highlights(input, address, 0, rule);
        }
        let (before, after) = render_with_rules(input, vec![rule.clone()]);
        for (index, character) in input.char_indices() {
            if character.is_whitespace() || character == '(' || character == ')' {
                assert_eq!(
                    before[index], after[index],
                    "context at {index} must stay unchanged"
                );
            }
        }
    }

    #[test]
    fn named_highlight_capture_selects_only_the_requested_span() {
        let mut rule = HighlightRuleSet::default_logs_and_ops().rules.remove(0);
        rule.pattern = r"prefix=(?P<highlight>ERROR)|ignored".into();
        let input = "prefix=ERROR ignored";
        let (before, after) = render_with_rules(input, vec![rule.clone()]);
        assert_eq!(before[..7], after[..7]);
        assert_rule_highlights(input, "ERROR", 0, &rule);
        assert_eq!(before[12..], after[12..]);
    }

    #[test]
    fn network_identifiers_share_one_refined_rule_and_palette() {
        let preset = HighlightRuleSet::default_logs_and_ops();
        let rule = rule_by_name(&preset, "Network Address / URL");
        assert_rule_highlights("10.0.1.5", "10.0.1.5", 0, rule);
        assert_rule_highlights("::1", "::1", 0, rule);
        assert_rule_highlights("db-1.example.com", "db-1.example.com", 0, rule);
        assert_rule_highlights(
            "https://api.example.com/v1",
            "https://api.example.com/v1",
            0,
            rule,
        );
    }

    #[test]
    fn built_in_palette_uses_eight_distinct_foregrounds_without_background_fills() {
        let preset = HighlightRuleSet::default_logs_and_ops();
        assert_eq!(preset.rules.len(), 8);
        let colors: Vec<_> = preset
            .rules
            .iter()
            .map(|rule| {
                assert_eq!(
                    rule.bg, None,
                    "{} should use a restrained foreground style",
                    rule.name
                );
                rule.fg.unwrap()
            })
            .collect();
        let mut unique = colors.clone();
        unique.sort_by_key(|color| (color.r, color.g, color.b));
        unique.dedup();
        assert_eq!(unique.len(), 8);

        for background in [RgbColor::from_hex(0x111827), RgbColor::from_hex(0xF7F4EE)] {
            let adapted: Vec<_> = preset
                .rules
                .iter()
                .map(|rule| readable_highlight_fg(rule.fg.unwrap(), background))
                .collect();
            for left in 0..adapted.len() {
                for right in 0..left {
                    let distance = [
                        (i32::from(adapted[left].r) - i32::from(adapted[right].r)).pow(2),
                        (i32::from(adapted[left].g) - i32::from(adapted[right].g)).pow(2),
                        (i32::from(adapted[left].b) - i32::from(adapted[right].b)).pow(2),
                    ]
                    .into_iter()
                    .sum::<i32>();
                    assert!(
                        distance >= 50 * 50,
                        "{} and {} become too similar on background {:?}",
                        preset.rules[left].name,
                        preset.rules[right].name,
                        background
                    );
                }
            }
        }
    }

    #[test]
    fn all_builtin_foregrounds_are_readable_on_light_and_dark_backgrounds() {
        let light = RgbColor::from_hex(0xFFFFFF);
        let dark = RgbColor::from_hex(0x111827);
        for rule in HighlightRuleSet::default_logs_and_ops().rules {
            let Some(fg) = rule.fg else { continue };
            for bg in [Some(light), Some(dark), rule.bg].into_iter().flatten() {
                let readable = readable_highlight_fg(fg, bg);
                assert!(
                    contrast_ratio(readable, bg) >= MIN_HIGHLIGHT_CONTRAST,
                    "{}",
                    rule.name
                );
            }
        }
    }

    #[test]
    fn expanded_highlighting_keeps_copied_text_unchanged() {
        let input = "iNfO: connection timed out; status=503; https://api.example.com/v1";
        let preset = HighlightRuleSet::default_logs_and_ops();
        let matcher = HighlightMatcher::compile(preset.rules).unwrap();
        let engine =
            TerminalEngine::new(TerminalSize::new(100, 1), 100, TerminalPalette::default());
        engine.feed_bytes(input.as_bytes());
        let mut snapshot = engine.snapshot(true);
        matcher.apply_to_row(&mut snapshot.cells[0]);
        engine.set_selection(Some(SelectionRange {
            start: GridPoint { line: 0, col: 0 },
            end: GridPoint {
                line: 0,
                col: input.len(),
            },
            kind: SelectionKind::Character,
        }));
        assert_eq!(engine.selected_text().as_deref(), Some(input));
    }

    #[test]
    fn highlight_rejects_invalid_regex() {
        let bad = vec![HighlightRule {
            id: Uuid::new_v4(),
            name: "Broken".to_string(),
            pattern: "[unclosed".to_string(),
            fg: None,
            bg: None,
            bold: false,
            underline: false,
            enabled: true,
        }];
        assert!(HighlightMatcher::compile(bad).is_err());
    }

    #[test]
    fn highlight_foreground_is_adapted_for_light_and_dark_cells() {
        let yellow = RgbColor::from_hex(0xFDE047);
        let light = RgbColor::from_hex(0xFFFFFF);
        let dark = RgbColor::from_hex(0x111827);

        assert_eq!(readable_highlight_fg(yellow, dark), yellow);
        let adapted = readable_highlight_fg(yellow, light);
        assert_ne!(adapted, yellow);
        assert!(contrast_ratio(adapted, light) >= MIN_HIGHLIGHT_CONTRAST);
    }

    #[test]
    fn highlight_and_search_cover_trailing_wide_char_spacer() {
        let bg = RgbColor::from_hex(0x7F1D1D);
        let rule = HighlightRule {
            id: Uuid::new_v4(),
            name: "CJK Error".to_string(),
            pattern: "错误".to_string(),
            fg: Some(RgbColor::from_hex(0xFFFFFF)),
            bg: Some(bg),
            bold: true,
            underline: false,
            enabled: true,
        };
        let matcher = HighlightMatcher::compile(vec![rule]).unwrap();
        let engine = TerminalEngine::new(TerminalSize::new(20, 1), 100, TerminalPalette::default());
        engine.feed_bytes("日志错误结束".as_bytes());
        engine.set_highlighter(Some(std::sync::Arc::new(matcher)));

        let snap = engine.snapshot(true);
        assert_eq!(snap.cells[0][4].c, '错');
        assert_eq!(snap.cells[0][4].bg, bg);
        assert_eq!(snap.cells[0][5].bg, bg);
        assert_eq!(snap.cells[0][6].c, '误');
        assert_eq!(snap.cells[0][6].bg, bg);
        assert_eq!(snap.cells[0][7].bg, bg);
        assert!(snap.cells[0][7].flags.wide_char_spacer);

        let (total, active) = engine.search("错误", true, false);
        assert_eq!(total, 1);
        assert_eq!(active, Some(0));
        let (_, _, matches) = engine.search_results();
        assert_eq!(matches[0].start_col, 4);
        assert_eq!(matches[0].end_col, 7);
    }
}
