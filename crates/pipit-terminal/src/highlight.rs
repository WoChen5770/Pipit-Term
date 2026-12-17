use pipit_core::HighlightRule;
use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};

use crate::snapshot::RenderCell;

const REGEX_SIZE_LIMIT: usize = 2 * 1024 * 1024;

/// Compiled keyword highlighting matcher operating solely on visible `RenderSnapshot` rows
/// without mutating underlying `alacritty_terminal` grid cells or plain-text copy output.
pub struct HighlightMatcher {
    rules: Vec<HighlightRule>,
    set: RegexSet,
    compiled: Vec<Regex>,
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
        for rule in &enabled {
            let re = RegexBuilder::new(&rule.pattern)
                .size_limit(REGEX_SIZE_LIMIT)
                .build()
                .map_err(|e| format!("invalid regex '{}': {e}", rule.name))?;
            compiled.push(re);
        }

        Ok(Self {
            rules: enabled,
            set,
            compiled,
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

        let matches = self.set.matches(&row_text);
        if !matches.matched_any() {
            return;
        }

        // Apply in reverse order so earlier rules win on overlapping columns.
        let matched_indices: Vec<usize> = matches.into_iter().collect();
        for &idx in matched_indices.iter().rev() {
            let rule = &self.rules[idx];
            let re = &self.compiled[idx];
            for m in re.find_iter(&row_text) {
                if m.start() < byte_to_col.len() && m.end() > m.start() {
                    let start_col = byte_to_col[m.start()];
                    let end_col = byte_to_col[(m.end() - 1).min(byte_to_col.len() - 1)];
                    for cell in &mut row_cells[start_col..=end_col] {
                        if let Some(fg) = rule.fg {
                            cell.fg = fg;
                        }
                        if let Some(bg) = rule.bg {
                            cell.bg = bg;
                        }
                        if rule.bold {
                            cell.flags.bold = true;
                        }
                        if rule.underline {
                            cell.flags.underline = true;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pipit_core::{HighlightRuleSet, RgbColor, TerminalPalette, TerminalSize};
    use uuid::Uuid;

    use super::*;
    use crate::engine::TerminalEngine;
    use crate::snapshot::{GridPoint, SelectionKind, SelectionRange};

    #[test]
    fn highlight_matcher_overlays_snapshot_without_altering_copy_text() {
        let preset = HighlightRuleSet::default_logs_and_ops();
        let matcher = HighlightMatcher::compile(preset.rules).unwrap();

        let engine =
            TerminalEngine::new(TerminalSize::new(80, 10), 100, TerminalPalette::default());
        engine.feed_bytes(b"2026-12-06 ERROR failed connecting to 10.0.1.5");

        let mut snap = engine.snapshot(true);
        matcher.apply_to_row(&mut snap.cells[0]);

        // "ERROR" starts at col 11 -> red fg + dark red bg + bold
        assert_eq!(snap.cells[0][11].fg, RgbColor::from_hex(0xFCA5A5));
        assert_eq!(snap.cells[0][11].bg, RgbColor::from_hex(0x450A0A));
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
}
