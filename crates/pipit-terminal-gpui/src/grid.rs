use std::sync::Arc;

use gpui_kit::{App, LineLayout, Pixels, ShapedLine, SharedString, TextRun, Window, font, px};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone)]
pub(crate) struct TerminalFontGrid {
    pub family: SharedString,
    pub raw_cell_width: f32,
    pub batch_styles: [bool; 4],
}

use crate::fonts::{fixed_advance, resolve_terminal_font as available_family};

pub(crate) fn load_font_grid(
    requested: &SharedString,
    font_size: Pixels,
    window: &Window,
    cx: &App,
) -> TerminalFontGrid {
    let names = crate::fonts::all_terminal_font_names(window, cx);
    let family = available_family(requested, &names)
        .or_else(|| {
            names
                .iter()
                .find(|name| fixed_advance(name, font_size, false, false, window).is_some())
                .cloned()
        })
        .or_else(|| names.first().cloned())
        .unwrap_or_else(|| requested.to_string());
    let face = font(family.clone());
    let system = window.text_system();
    let base_advance = system
        .advance(system.resolve_font(&face), font_size, 'M')
        .map(|advance| f32::from(advance.width))
        .unwrap_or(0.0);
    let raw_cell_width = if base_advance.is_finite() && base_advance > 0.0 {
        base_advance
    } else {
        f32::from(font_size) * 0.55
    };
    let batch_styles = std::array::from_fn(|style| {
        fixed_advance(&family, font_size, style & 1 != 0, style & 2 != 0, window)
            .is_some_and(|width| (width - base_advance).abs() <= 0.01)
    });
    TerminalFontGrid {
        family: family.into(),
        raw_cell_width,
        batch_styles,
    }
}

/// Map text byte offsets to engine columns; grapheme continuations share a cell.
fn byte_columns(text: &str) -> (Vec<usize>, usize) {
    let mut map = vec![0; text.len() + 1];
    let mut column = 0;
    for (start, grapheme) in text.grapheme_indices(true) {
        map[start..start + grapheme.len()].fill(column);
        column += grapheme.width().max(1);
    }
    map[text.len()] = column;
    (map, column)
}

/// Reposition by byte index rather than guessing columns from glyph advances.
/// A ligature spanning several cells keeps its shape and its following column.
pub(crate) fn align_grid_line(mut shaped: ShapedLine, cell_width: Pixels) -> ShapedLine {
    let (columns, width) = byte_columns(&shaped.text);
    let mut layout = LineLayout {
        font_size: shaped.font_size,
        width: px(width as f32 * f32::from(cell_width)),
        ascent: shaped.ascent,
        descent: shaped.descent,
        runs: shaped.runs.clone(),
        len: shaped.len,
    };
    let mut anchors = vec![None::<(usize, Pixels)>; width + 1];
    for run in &layout.runs {
        for glyph in &run.glyphs {
            let index = glyph.index.min(shaped.text.len());
            let anchor = &mut anchors[columns[index]];
            if anchor.is_none_or(|(prior, _)| index < prior) {
                *anchor = Some((index, glyph.position.x));
            }
        }
    }
    for run in &mut layout.runs {
        for glyph in &mut run.glyphs {
            let column = columns[glyph.index.min(shaped.text.len())];
            if let Some((_, anchor)) = anchors[column] {
                glyph.position.x =
                    px(column as f32 * f32::from(cell_width)) + (glyph.position.x - anchor);
            }
        }
    }
    *shaped = Arc::new(layout);
    shaped
}

pub(crate) fn shape_grid_line(
    text: SharedString,
    font_size: Pixels,
    runs: &[TextRun],
    cell_width: Pixels,
    window: &Window,
) -> ShapedLine {
    align_grid_line(
        window.text_system().shape_line(text, font_size, runs, None),
        cell_width,
    )
}

pub(crate) fn preedit_column_for_utf16(text: &str, offset: usize) -> usize {
    let mut units = 0;
    let mut column = 0;
    for grapheme in text.graphemes(true) {
        let next = units + grapheme.encode_utf16().count();
        if offset < next {
            break;
        }
        units = next;
        column += grapheme.width().max(1);
    }
    column
}

pub(crate) fn preedit_utf16_for_column(text: &str, target: usize) -> usize {
    let mut units = 0;
    let mut column = 0;
    for grapheme in text.graphemes(true) {
        if target < column + grapheme.width().max(1) {
            break;
        }
        units += grapheme.encode_utf16().count();
        column += grapheme.width().max(1);
    }
    units
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{FontId, GlyphId, ShapedGlyph, ShapedRun, point};

    fn layout(text: &str, glyphs: &[(usize, f32)]) -> ShapedLine {
        let mut line = ShapedLine::default();
        line.text = text.to_owned().into();
        *line = Arc::new(LineLayout {
            font_size: px(14.0),
            width: px(100.0),
            ascent: px(10.0),
            descent: px(4.0),
            len: text.len(),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs: glyphs
                    .iter()
                    .map(|&(index, x)| ShapedGlyph {
                        id: GlyphId(0),
                        position: point(px(x), px(0.0)),
                        index,
                        is_emoji: false,
                    })
                    .collect(),
            }],
        });
        line
    }

    #[test]
    fn equal_ascii_columns_align_with_narrow_wide_and_digit_advances() {
        for (text, advance) in [
            ("iiiiiiiiii|", 2.0),
            ("WWWWWWWWWW|", 12.0),
            ("0123456789|", 8.0),
        ] {
            let glyphs: Vec<_> = text
                .char_indices()
                .enumerate()
                .map(|(column, (index, _))| (index, column as f32 * advance))
                .collect();
            let shaped = align_grid_line(layout(text, &glyphs), px(8.5));
            assert_eq!(shaped.runs[0].glyphs.last().unwrap().position.x, px(85.0));
            assert_eq!(shaped.width, px(93.5));
        }
    }

    #[test]
    fn combining_marks_ligatures_and_cjk_preserve_following_columns() {
        let combining = align_grid_line(
            layout("e\u{301}|", &[(0, 0.0), (1, 3.0), (3, 5.0)]),
            px(8.0),
        );
        assert_eq!(combining.runs[0].glyphs[1].position.x, px(3.0));
        assert_eq!(combining.runs[0].glyphs[2].position.x, px(8.0));
        let ligature = align_grid_line(layout("ffi|", &[(0, 0.0), (3, 18.0)]), px(8.0));
        assert_eq!(ligature.runs[0].glyphs[1].position.x, px(24.0));
        let cjk = align_grid_line(
            layout(
                "你好世界啊|",
                &[
                    (0, 0.0),
                    (3, 15.0),
                    (6, 30.0),
                    (9, 45.0),
                    (12, 60.0),
                    (15, 75.0),
                ],
            ),
            px(8.0),
        );
        assert_eq!(cjk.runs[0].glyphs.last().unwrap().position.x, px(80.0));
    }

    #[test]
    fn ime_offsets_do_not_split_surrogates_or_combining_clusters() {
        let text = "A😀中e\u{301}";
        assert_eq!(preedit_column_for_utf16(text, 2), 1);
        assert_eq!(preedit_column_for_utf16(text, 3), 3);
        assert_eq!(preedit_column_for_utf16(text, 5), 5);
        assert_eq!(preedit_column_for_utf16(text, 6), 6);
        assert_eq!(preedit_utf16_for_column(text, 2), 1);
        assert_eq!(preedit_utf16_for_column(text, 4), 3);
        assert_eq!(preedit_utf16_for_column(text, 6), 6);
    }

    #[test]
    fn missing_font_uses_an_available_monospace_family() {
        let names = vec![
            "Arial".to_owned(),
            "Menlo".to_owned(),
            "Consolas".to_owned(),
        ];
        assert_eq!(available_family("arial", &names).as_deref(), Some("Arial"));
        let fallback = available_family("Missing Font", &names).unwrap();
        assert!(fallback == "Menlo" || fallback == "Consolas");
    }
}
