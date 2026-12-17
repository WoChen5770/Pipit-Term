use std::sync::Arc;

use chrono::{Local, TimeZone};
use gpui_kit::*;
use pipit_core::{RgbColor, SessionRegistry, TerminalSize};
use pipit_terminal::{CursorStyle, RenderCell, RenderSnapshot, TerminalSession};

use crate::grid::shape_grid_line;
use crate::url::HoveredLink;
use crate::view::TerminalView;

/// Padding around the terminal cell grid inside the element bounds.
pub const TERMINAL_PADDING_PX: f32 = 6.0;

/// Layout metrics computed during `prepaint` and shared back to `TerminalView`
/// for mouse hit-testing and macOS IME `bounds_for_range`.
#[derive(Debug, Clone, Copy)]
pub struct TerminalLayoutMetrics {
    pub bounds: Bounds<Pixels>,
    pub cell_width: Pixels,
    pub line_height: Pixels,
    pub padding_px: f32,
    pub gutter_width: Pixels,
    pub cols: usize,
    pub rows: usize,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub scale_factor: f32,
}

impl Default for TerminalLayoutMetrics {
    fn default() -> Self {
        Self {
            bounds: Bounds::default(),
            cell_width: px(8.0),
            line_height: px(16.0),
            padding_px: TERMINAL_PADDING_PX,
            gutter_width: px(0.0),
            cols: 80,
            rows: 24,
            cursor_row: 0,
            cursor_col: 0,
            scale_factor: 1.0,
        }
    }
}

impl TerminalLayoutMetrics {
    pub fn grid_origin(&self) -> Point<Pixels> {
        let scale = self.scale_factor.max(1.0);
        let snap = |coordinate: Pixels| px((f32::from(coordinate) * scale).round() / scale);
        point(
            snap(self.bounds.origin.x + px(self.padding_px) + self.gutter_width),
            snap(self.bounds.origin.y + px(self.padding_px)),
        )
    }

    /// Convert a window-space pixel point into a `(row, col)` cell coordinate.
    pub fn point_to_cell(&self, pos: Point<Pixels>) -> (usize, usize) {
        let origin = self.grid_origin();
        let rel_x = (pos.x - origin.x).max(px(0.0));
        let rel_y = (pos.y - origin.y).max(px(0.0));
        let col = if f32::from(self.cell_width) > 0.0 {
            (f32::from(rel_x) / f32::from(self.cell_width)).floor() as usize
        } else {
            0
        };
        let row = if f32::from(self.line_height) > 0.0 {
            (f32::from(rel_y) / f32::from(self.line_height)).floor() as usize
        } else {
            0
        };
        (
            row.min(self.rows.saturating_sub(1)),
            col.min(self.cols.saturating_sub(1)),
        )
    }

    /// Screen-space pixel bounds of a cell `(row, col)` (used by macOS IME candidate positioning).
    pub fn cell_bounds(&self, row: usize, col: usize) -> Bounds<Pixels> {
        let origin = self.grid_origin();
        let x = origin.x + px(col as f32 * f32::from(self.cell_width));
        let y = origin.y + px(row as f32 * f32::from(self.line_height));
        Bounds {
            origin: point(x, y),
            size: size(self.cell_width, self.line_height),
        }
    }
}

/// Custom GPUI `Element` rendering a `TerminalSession` with Retina-snapped grid metrics,
/// batched background quads, shaped text runs with ligatures, CJK double-width alignment,
/// cursor rendering, and inline IME preedit overlay.
pub struct TerminalElement {
    view: Entity<TerminalView>,
    session: Option<Arc<TerminalSession>>,
    offline_engine: Option<Arc<pipit_terminal::TerminalEngine>>,
    registry: Arc<SessionRegistry>,
    focus_handle: FocusHandle,
    font_family: SharedString,
    font_size: Pixels,
    line_height_multiplier: f32,
    padding_px: f32,
    font_ligatures: bool,
    cursor_blink_visible: bool,
    ime_preedit: Option<String>,
    hovered_link: Option<HoveredLink>,
    timestamps: bool,
    zebra_stripes: bool,
    background_alpha: f32,
    defer_resize: bool,
}

impl TerminalElement {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        view: Entity<TerminalView>,
        session: Option<Arc<TerminalSession>>,
        offline_engine: Option<Arc<pipit_terminal::TerminalEngine>>,
        registry: Arc<SessionRegistry>,
        focus_handle: FocusHandle,
        font_family: SharedString,
        font_size: Pixels,
        line_height_multiplier: f32,
        padding_px: f32,
        font_ligatures: bool,
        cursor_blink_visible: bool,
        ime_preedit: Option<String>,
        hovered_link: Option<HoveredLink>,
        timestamps: bool,
        zebra_stripes: bool,
        background_alpha: f32,
        defer_resize: bool,
    ) -> Self {
        Self {
            view,
            session,
            offline_engine,
            registry,
            focus_handle,
            font_family,
            font_size,
            line_height_multiplier,
            padding_px: padding_px.clamp(0.0, 32.0),
            font_ligatures,
            cursor_blink_visible,
            ime_preedit,
            hovered_link,
            timestamps,
            zebra_stripes,
            background_alpha,
            defer_resize,
        }
    }
}

pub struct TerminalPrepaintState {
    snapshot: Option<RenderSnapshot>,
    metrics: TerminalLayoutMetrics,
    font_size: Pixels,
    font_family: SharedString,
    batch_styles: [bool; 4],
    ghost_hint: Option<String>,
    inline_images: Vec<(pipit_terminal::InlinePlacement, Arc<RenderImage>)>,
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = TerminalPrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        let layout_id = window.request_layout(style, [], cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let scale = window.scale_factor().max(1.0);
        let font_grid = self.view.update(cx, |view, cx| {
            view.font_grid(&self.font_family, self.font_size, window, cx)
        });
        let raw_cell_w = font_grid.raw_cell_width;
        let raw_line_h = (f32::from(self.font_size) * self.line_height_multiplier).max(8.0);

        let cell_width = px((raw_cell_w * scale).round() / scale);
        let line_height = px((raw_line_h * scale).round() / scale);

        let inner_w = (f32::from(bounds.size.width) - 2.0 * self.padding_px).max(1.0);
        let inner_h = (f32::from(bounds.size.height) - 2.0 * self.padding_px).max(1.0);

        let gutter_width = if self.timestamps && inner_w >= 22.0 * f32::from(cell_width) {
            cell_width * 10.0
        } else {
            px(0.0)
        };
        let cols =
            (((inner_w - f32::from(gutter_width)) / f32::from(cell_width)).floor() as u16).max(2);
        let rows = ((inner_h / f32::from(line_height)).floor() as u16).max(1);

        let focused = self.focus_handle.is_focused(window);
        let snapshot = if let Some(ref session) = self.session {
            if !self.defer_resize {
                let target_size = TerminalSize::with_cell_pixels(
                    cols,
                    rows,
                    f32::from(cell_width).round() as u16,
                    f32::from(line_height).round() as u16,
                );
                let _ = session.resize(target_size, &self.registry);
            }
            let mut snapshot = session.engine().snapshot(focused);
            if !self.view.read(cx).show_command_blocks {
                snapshot.command_blocks.clear();
            }
            Some(snapshot)
        } else if let Some(engine) = &self.offline_engine {
            // Adapt the isolated viewport without ever resizing a transport.
            engine.resize(TerminalSize::new(engine.size().cols, rows));
            Some(engine.snapshot(false))
        } else {
            None
        };

        let (cursor_row, cursor_col) = snapshot
            .as_ref()
            .map(|s| (s.cursor.row, s.cursor.col))
            .unwrap_or((0, 0));

        let metrics = TerminalLayoutMetrics {
            bounds,
            cell_width,
            line_height,
            padding_px: self.padding_px,
            gutter_width,
            cols: usize::from(cols),
            rows: usize::from(rows),
            cursor_row,
            cursor_col,
            scale_factor: scale,
        };

        // Update view's cached layout metrics for mouse hit-testing & IME bounds_for_range.
        let ghost_hint = self.view.update(cx, |view, cx| {
            let previous = view.layout_metrics();
            let changed = previous.bounds != metrics.bounds
                || previous.cursor_row != metrics.cursor_row
                || previous.cursor_col != metrics.cursor_col
                || previous.cell_width != metrics.cell_width
                || previous.line_height != metrics.line_height
                || previous.gutter_width != metrics.gutter_width;
            view.set_layout_metrics(metrics);
            if focused && changed {
                cx.notify();
            }
            if focused {
                snapshot
                    .as_ref()
                    .zip(self.session.as_deref())
                    .and_then(|(snapshot, session)| view.history_suggestion(session, snapshot))
            } else {
                None
            }
        });

        let inline_images = snapshot.as_ref().map_or_else(Vec::new, |snapshot| {
            self.view
                .update(cx, |view, _| view.inline_textures(snapshot, window))
        });

        TerminalPrepaintState {
            snapshot,
            metrics,
            font_size: self.font_size,
            font_family: font_grid.family,
            batch_styles: font_grid.batch_styles,
            ghost_hint,
            inline_images,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let paint_bounds = prepaint.metrics.bounds;
        // Register native macOS IME input handler bound to this terminal element's visible bounds.
        window.handle_input(
            &self.focus_handle,
            ElementInputHandler::new(paint_bounds, self.view.clone()),
            cx,
        );

        // Clip all terminal drawing (quads, glyphs, underlines, cursors, IME preedit) strictly
        // inside pane bounds so wide glyphs or overlays never bleed into sibling panes/chrome.
        window.with_content_mask(
            Some(ContentMask {
                bounds: paint_bounds,
            }),
            |window| {
                let Some(ref snap) = prepaint.snapshot else {
                    window.paint_quad(fill(
                        paint_bounds,
                        rgb_to_hsla(RgbColor::from_hex(0x16181D), 1.0),
                    ));
                    return;
                };

                let metrics = prepaint.metrics;
                let grid_origin = metrics.grid_origin();
                let origin_x = grid_origin.x;
                let origin_y = grid_origin.y;
                let cell_w = f32::from(metrics.cell_width);
                let line_h = f32::from(metrics.line_height);

                // -------------------------------------------------------------------
                // Pass 1: Base background + run-length merged non-default cell backgrounds
                // -------------------------------------------------------------------
                window.paint_quad(fill(
                    paint_bounds,
                    rgb_to_hsla(snap.default_bg, self.background_alpha),
                ));

                for (row_idx, row_cells) in snap.cells.iter().enumerate() {
                    let y = origin_y + px(row_idx as f32 * line_h);
                    if self.zebra_stripes
                        && !snap.modes.alt_screen
                        && (row_idx + snap.history_size).saturating_sub(snap.display_offset) % 2 == 1
                    {
                        let stripe = Bounds {
                            origin: point(origin_x - metrics.gutter_width, y),
                            size: size(
                                px(snap.cols as f32 * cell_w) + metrics.gutter_width,
                                metrics.line_height,
                            ),
                        };
                        window.paint_quad(fill(stripe, rgb_to_hsla(snap.default_fg, 0.045)));
                    }
                    let mut col = 0;
                    while col < row_cells.len() {
                        let bg = row_cells[col].bg;
                        if bg == snap.default_bg {
                            col += 1;
                            continue;
                        }
                        let start_col = col;
                        while col < row_cells.len() && row_cells[col].bg == bg {
                            col += 1;
                        }
                        let quad_bounds = Bounds {
                            origin: point(origin_x + px(start_col as f32 * cell_w), y),
                            size: size(px((col - start_col) as f32 * cell_w), metrics.line_height),
                        };
                        window.paint_quad(fill(quad_bounds, rgb_to_hsla(bg, 1.0)));
                    }
                }

                let visible_top = -(snap.display_offset as i32);
                let grid_clip = Bounds {
                    origin: grid_origin,
                    size: size(px(snap.cols as f32 * cell_w), px(snap.rows as f32 * line_h)),
                }
                .intersect(&paint_bounds);
                for (item, texture) in &prepaint.inline_images {
                    if item.image.width == 0 || item.image.height == 0 {
                        continue;
                    }
                    let native_width = item.image.width as f32 / metrics.scale_factor;
                    let native_height = item.image.height as f32 / metrics.scale_factor;
                    let width = item.columns.map(|cols| f32::from(cols) * cell_w);
                    let height = item.rows.map(|rows| f32::from(rows) * line_h);
                    let width_px = width
                        .or_else(|| height.map(|value| value * native_width / native_height))
                        .unwrap_or(native_width);
                    let height_px = height
                        .or_else(|| width.map(|value| value * native_height / native_width))
                        .unwrap_or(native_height);
                    let image_bounds = Bounds {
                        origin: point(
                            origin_x + px(item.at.col as f32 * cell_w),
                            origin_y + px((item.at.line - visible_top) as f32 * line_h),
                        ),
                        size: size(px(width_px), px(height_px)),
                    };
                    let _ = window.paint_image(
                        grid_clip,
                        image_bounds,
                        Corners::default(),
                        Arc::clone(texture),
                        0,
                        false,
                    );
                }
                for block in &snap.command_blocks {
                    if block.output.is_none() {
                        continue;
                    }
                    let start = (block.prompt.line - visible_top).max(0) as usize;
                    let end_line = block
                        .end
                        .map_or(snap.cursor.row as i32 + visible_top, |end| end.line);
                    let end = (end_line + 1 - visible_top).clamp(0, snap.rows as i32) as usize;
                    if end <= start {
                        continue;
                    }
                    let status = match block.exit_code {
                        Some(0) => RgbColor::from_hex(0x36a875),
                        Some(_) => RgbColor::from_hex(0xe6686e),
                        None => snap.default_fg,
                    };
                    let indicator = Bounds {
                        origin: point(
                            (origin_x - px(4.0)).max(paint_bounds.origin.x),
                            origin_y + px(start as f32 * line_h + 1.0),
                        ),
                        size: size(px(2.0), px((end - start) as f32 * line_h - 2.0)),
                    };
                    window.paint_quad(fill(indicator, rgb_to_hsla(status, 0.85)));
                }

                // -------------------------------------------------------------------
                // Pass 2: Selection & Search match highlights
                // -------------------------------------------------------------------
                if snap.selection.is_some() {
                    let sel_color = rgb_to_hsla(snap.selection_bg, 0.55);
                    for row_idx in 0..snap.rows {
                        let y = origin_y + px(row_idx as f32 * line_h);
                        let mut col = 0;
                        while col < snap.cols {
                            if !snap.is_selected(row_idx, col) {
                                col += 1;
                                continue;
                            }
                            let start_col = col;
                            while col < snap.cols && snap.is_selected(row_idx, col) {
                                col += 1;
                            }
                            let quad_bounds = Bounds {
                                origin: point(origin_x + px(start_col as f32 * cell_w), y),
                                size: size(
                                    px((col - start_col) as f32 * cell_w),
                                    metrics.line_height,
                                ),
                            };
                            window.paint_quad(fill(quad_bounds, sel_color));
                        }
                    }
                }

                for &(row_idx, start_col, end_col, is_active) in &snap.visible_search_matches {
                    if row_idx < snap.rows && start_col <= end_col {
                        let color = if is_active {
                            rgb_to_hsla(snap.search_active_bg, 0.75)
                        } else {
                            rgb_to_hsla(snap.search_match_bg, 0.55)
                        };
                        let quad_bounds = Bounds {
                            origin: point(
                                origin_x + px(start_col as f32 * cell_w),
                                origin_y + px(row_idx as f32 * line_h),
                            ),
                            size: size(
                                px((end_col - start_col + 1) as f32 * cell_w),
                                metrics.line_height,
                            ),
                        };
                        window.paint_quad(fill(quad_bounds, color));
                    }
                }

                // -------------------------------------------------------------------
                // Pass 2.5: Block cursor fill painted BEFORE Pass 3 text runs so the
                // covered glyph paints cleanly on top with a high-contrast foreground.
                // -------------------------------------------------------------------
                let cursor_visible = snap.cursor.visible
                    && snap.cursor.style != CursorStyle::Hidden
                    && (self.cursor_blink_visible || snap.cursor.style == CursorStyle::HollowBlock);
                let ime_active = self.ime_preedit.as_ref().is_some_and(|s| !s.is_empty());

                let block_cursor_override =
                    if cursor_visible && snap.cursor.style == CursorStyle::Block && !ime_active {
                        let cur_x = origin_x + px(snap.cursor.col as f32 * cell_w);
                        let cur_y = origin_y + px(snap.cursor.row as f32 * line_h);
                        let is_wide = snap
                            .cells
                            .get(snap.cursor.row)
                            .and_then(|r| r.get(snap.cursor.col))
                            .is_some_and(|c| c.flags.wide_char);
                        let width = if is_wide {
                            px(cell_w * 2.0)
                        } else {
                            metrics.cell_width
                        };
                        let cur_bounds = Bounds {
                            origin: point(cur_x, cur_y),
                            size: size(width, metrics.line_height),
                        };
                        window.paint_quad(fill(cur_bounds, rgb_to_hsla(snap.cursor_color, 1.0)));
                        Some((
                            snap.cursor.row,
                            snap.cursor.col,
                            contrasting_cursor_fg(snap.cursor_color, snap.default_bg),
                        ))
                    } else {
                        None
                    };

                // -------------------------------------------------------------------
                // Pass 3: Batched foreground text runs (with ligatures) + CJK 2-cell positioning
                // -------------------------------------------------------------------
                for (row_idx, row_cells) in snap.cells.iter().enumerate() {
                    if metrics.gutter_width > px(0.0)
                        && let Some(Some(timestamp)) = snap.row_timestamps.get(row_idx)
                    {
                        let label = format_local_row_timestamp(*timestamp);
                        paint_terminal_annotation(
                            label,
                            point(
                                origin_x - metrics.gutter_width,
                                origin_y + px(row_idx as f32 * line_h),
                            ),
                            rgb_to_hsla(snap.default_fg, 0.56),
                            prepaint,
                            window,
                            cx,
                        );
                    }
                    let y = origin_y + px(row_idx as f32 * line_h);
                    let row_cursor_override = block_cursor_override
                        .filter(|(r, _, _)| *r == row_idx)
                        .map(|(_, col, fg)| (col, fg));
                    paint_row_text(
                        row_cells,
                        origin_x,
                        y,
                        cell_w,
                        metrics.line_height,
                        prepaint.font_size,
                        &prepaint.font_family,
                        self.font_ligatures,
                        &prepaint.batch_styles,
                        row_cursor_override,
                        window,
                        cx,
                    );
                }

                // Hovered URL underline
                if let Some(ref link) = self.hovered_link
                    && link.row < snap.rows
                    && link.start_col <= link.end_col
                {
                    let y = origin_y + px((link.row + 1) as f32 * line_h) - px(2.0);
                    let quad_bounds = Bounds {
                        origin: point(origin_x + px(link.start_col as f32 * cell_w), y),
                        size: size(
                            px((link.end_col - link.start_col + 1) as f32 * cell_w),
                            px(1.5),
                        ),
                    };
                    window.paint_quad(fill(quad_bounds, rgb_to_hsla(snap.cursor_color, 0.95)));
                }

                if let Some(hint) = &prepaint.ghost_hint {
                    paint_terminal_annotation(
                        hint.clone(),
                        point(
                            origin_x + px(snap.cursor.col as f32 * cell_w),
                            origin_y + px(snap.cursor.row as f32 * line_h),
                        ),
                        rgb_to_hsla(snap.default_fg, 0.48),
                        prepaint,
                        window,
                        cx,
                    );
                }

                // -------------------------------------------------------------------
                // Pass 4: Non-block cursors (Beam, Underline, HollowBlock) & IME preedit
                // -------------------------------------------------------------------
                if cursor_visible && snap.cursor.style != CursorStyle::Block {
                    let cur_x = origin_x + px(snap.cursor.col as f32 * cell_w);
                    let cur_y = origin_y + px(snap.cursor.row as f32 * line_h);
                    let cur_color = rgb_to_hsla(snap.cursor_color, 0.9);

                    match snap.cursor.style {
                        CursorStyle::Beam => {
                            let cur_bounds = Bounds {
                                origin: point(cur_x, cur_y),
                                size: size(px(2.0), metrics.line_height),
                            };
                            window.paint_quad(fill(cur_bounds, cur_color));
                        }
                        CursorStyle::Underline => {
                            let cur_bounds = Bounds {
                                origin: point(cur_x, cur_y + metrics.line_height - px(2.0)),
                                size: size(metrics.cell_width, px(2.0)),
                            };
                            window.paint_quad(fill(cur_bounds, cur_color));
                        }
                        CursorStyle::HollowBlock => {
                            let cur_bounds = Bounds {
                                origin: point(cur_x, cur_y),
                                size: size(metrics.cell_width, metrics.line_height),
                            };
                            window.paint_quad(outline(cur_bounds, cur_color, BorderStyle::Solid));
                        }
                        CursorStyle::Block | CursorStyle::Hidden => {}
                    }
                }

                // Active macOS IME marked text (inline underlined preedit at cursor cell)
                if let Some(ref preedit) = self.ime_preedit
                    && !preedit.is_empty()
                {
                    let cur_x = origin_x + px(snap.cursor.col as f32 * cell_w);
                    let cur_y = origin_y + px(snap.cursor.row as f32 * line_h);
                    let font = make_font(&prepaint.font_family, false, false, self.font_ligatures);
                    let fg = rgb_to_hsla(snap.default_fg, 1.0);
                    let run = TextRun {
                        len: preedit.len(),
                        font,
                        color: fg,
                        background_color: None,
                        underline: Some(UnderlineStyle {
                            color: Some(rgb_to_hsla(snap.cursor_color, 1.0)),
                            thickness: px(1.5),
                            wavy: false,
                        }),
                        strikethrough: None,
                    };
                    let shaped = shape_grid_line(
                        SharedString::from(preedit.clone()),
                        prepaint.font_size,
                        &[run],
                        metrics.cell_width,
                        window,
                    );
                    let bg_bounds = Bounds {
                        origin: point(cur_x, cur_y),
                        size: size(shaped.width.max(metrics.cell_width), metrics.line_height),
                    };
                    window.paint_quad(fill(bg_bounds, rgb_to_hsla(snap.selection_bg, 0.95)));
                    let _ = shaped.paint(
                        point(cur_x, cur_y),
                        metrics.line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            },
        );
    }
}

fn paint_terminal_annotation(
    text: String,
    origin: Point<Pixels>,
    color: Hsla,
    state: &TerminalPrepaintState,
    window: &mut Window,
    cx: &mut App,
) {
    let run = TextRun {
        len: text.len(),
        font: make_font(&state.font_family, false, false, false),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = shape_grid_line(
        text.into(),
        state.font_size,
        &[run],
        state.metrics.cell_width,
        window,
    );
    let _ = line.paint(
        origin,
        state.metrics.line_height,
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

/// Choose a high-contrast foreground color for text rendered on top of a filled block cursor.
pub fn contrasting_cursor_fg(cursor_color: RgbColor, default_bg: RgbColor) -> RgbColor {
    fn luminance(c: RgbColor) -> f64 {
        fn channel(byte: u8) -> f64 {
            let s = f64::from(byte) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
    }

    let l_cur = luminance(cursor_color);
    let l_bg = luminance(default_bg);
    let (hi, lo) = if l_cur >= l_bg {
        (l_cur, l_bg)
    } else {
        (l_bg, l_cur)
    };
    if (hi + 0.05) / (lo + 0.05) >= 4.5 {
        default_bg
    } else if l_cur > 0.35 {
        RgbColor::from_hex(0x0B0D12)
    } else {
        RgbColor::from_hex(0xFFFFFF)
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_row_text(
    row_cells: &[RenderCell],
    origin_x: Pixels,
    y: Pixels,
    cell_w: f32,
    line_height: Pixels,
    font_size: Pixels,
    font_family: &SharedString,
    font_ligatures: bool,
    batch_styles: &[bool; 4],
    cursor_override: Option<(usize, RgbColor)>,
    window: &mut Window,
    cx: &mut App,
) {
    let effective_fg = |c_idx: usize, cell: &RenderCell| -> RgbColor {
        match cursor_override {
            Some((cur_col, override_fg)) if c_idx == cur_col => override_fg,
            _ => cell.fg,
        }
    };

    let mut col = 0;
    while col < row_cells.len() {
        let cell = &row_cells[col];

        // Skip trailing spacer of a double-width character or blank unstyled spaces.
        if cell.flags.wide_char_spacer
            || (cell.c == ' '
                && cell.zerowidth.is_empty()
                && !cell.flags.underline
                && !cell.flags.strikethrough)
        {
            col += 1;
            continue;
        }

        let cell_fg = effective_fg(col, cell);

        // Double-width (CJK / Emoji) or combining-mark cells: position strictly at `col * cell_w`
        // so fallback fonts (PingFang SC / Apple Color Emoji) never cause column drift.
        let style = usize::from(cell.flags.bold) | (usize::from(cell.flags.italic) << 1);
        if cell.flags.wide_char
            || !cell.zerowidth.is_empty()
            || !cell.c.is_ascii()
            || !batch_styles[style]
        {
            let mut text = String::new();
            text.push(cell.c);
            for &zw in &cell.zerowidth {
                text.push(zw);
            }
            let x = origin_x + px(col as f32 * cell_w);
            // In-memory fonts are not visible to CoreText's system cascade.
            // Resolve private-use symbols explicitly while keeping patched primary fonts.
            let glyph_family =
                crate::fonts::font_for_private_use_glyph(font_family, cell.c, window).into();
            let run = build_text_run(text.len(), cell, cell_fg, &glyph_family, font_ligatures);
            let span = if cell.flags.wide_char { 2 } else { 1 };
            let mut shaped = window.text_system().shape_line(
                SharedString::from(text.clone()),
                font_size,
                std::slice::from_ref(&run),
                None,
            );
            let max_width = span as f32 * cell_w;
            if (cell.flags.wide_char || &glyph_family != font_family)
                && f32::from(shaped.width) > max_width
            {
                let fitted_size = font_size * (max_width / f32::from(shaped.width).max(1.0));
                shaped = window.text_system().shape_line(
                    SharedString::from(text),
                    fitted_size,
                    &[run],
                    None,
                );
            }
            let clip = Bounds {
                origin: point(x, y),
                size: size(px(span as f32 * cell_w), line_height),
            };
            window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                let _ = shaped.paint(point(x, y), line_height, TextAlign::Left, None, window, cx);
            });
            col += if cell.flags.wide_char { 2 } else { 1 };
            continue;
        }

        // Batch contiguous narrow cells with identical style into a single shaped run (enables ligatures).
        let start_col = col;
        let style_key = cell_style_key(cell, cell_fg);
        let mut batch = String::new();
        while col < row_cells.len() {
            let cur = &row_cells[col];
            let cur_fg = effective_fg(col, cur);
            if cur.flags.wide_char
                || cur.flags.wide_char_spacer
                || !cur.zerowidth.is_empty()
                || !cur.c.is_ascii()
                || cell_style_key(cur, cur_fg) != style_key
            {
                break;
            }
            // Break batch on long runs of plain spaces to avoid unnecessary shaping overhead.
            if cur.c == ' '
                && !cur.flags.underline
                && !cur.flags.strikethrough
                && col + 1 < row_cells.len()
                && row_cells[col + 1].c == ' '
            {
                break;
            }
            batch.push(cur.c);
            col += 1;
        }

        if !batch.is_empty() {
            let x = origin_x + px(start_col as f32 * cell_w);
            let run = build_text_run(batch.len(), cell, cell_fg, font_family, font_ligatures);
            let shaped = shape_grid_line(
                SharedString::from(batch),
                font_size,
                &[run],
                px(cell_w),
                window,
            );
            let _ = shaped.paint(point(x, y), line_height, TextAlign::Left, None, window, cx);
        }
    }
}

fn cell_style_key(cell: &RenderCell, fg: RgbColor) -> (RgbColor, bool, bool, bool, bool) {
    (
        fg,
        cell.flags.bold,
        cell.flags.italic,
        cell.flags.underline,
        cell.flags.strikethrough,
    )
}

fn build_text_run(
    len: usize,
    cell: &RenderCell,
    fg_rgb: RgbColor,
    font_family: &SharedString,
    font_ligatures: bool,
) -> TextRun {
    let fg = rgb_to_hsla(fg_rgb, 1.0);
    TextRun {
        len,
        font: make_font(
            font_family,
            cell.flags.bold,
            cell.flags.italic,
            font_ligatures,
        ),
        color: fg,
        background_color: None,
        underline: cell.flags.underline.then(|| UnderlineStyle {
            color: Some(fg),
            thickness: px(1.0),
            wavy: false,
        }),
        strikethrough: cell.flags.strikethrough.then(|| StrikethroughStyle {
            color: Some(fg),
            thickness: px(1.0),
        }),
    }
}

fn make_font(family: &SharedString, bold: bool, italic: bool, ligatures: bool) -> Font {
    Font {
        family: family.clone(),
        features: if ligatures {
            FontFeatures::default()
        } else {
            FontFeatures::disable_ligatures()
        },
        fallbacks: Some(FontFallbacks::from_fonts(
            crate::fonts::platform_font_fallbacks(),
        )),
        weight: if bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
    }
}

pub fn rgb_to_hsla(color: RgbColor, alpha: f32) -> Hsla {
    Rgba {
        r: color.r as f32 / 255.0,
        g: color.g as f32 / 255.0,
        b: color.b as f32 / 255.0,
        a: alpha,
    }
    .into()
}

/// Format a Unix epoch millisecond timestamp using the system's local timezone.
fn format_local_row_timestamp(timestamp_ms: u64) -> String {
    if let Ok(ms) = i64::try_from(timestamp_ms)
        && let Some(dt) = Local.timestamp_millis_opt(ms).single()
    {
        return dt.format("%H:%M:%S").to_string();
    }
    let seconds = (timestamp_ms / 1_000) % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::{TerminalLayoutMetrics, contrasting_cursor_fg, format_local_row_timestamp};
    use chrono::{Local, TimeZone};
    use gpui_kit::{Bounds, point, px, size};
    use pipit_core::RgbColor;

    #[test]
    fn contrasting_cursor_fg_picks_readable_color_for_dark_and_light_cursors() {
        // Light blue cursor on dark background -> dark background is high contrast.
        let fg_dark =
            contrasting_cursor_fg(RgbColor::from_hex(0x60A5FA), RgbColor::from_hex(0x16181D));
        assert_eq!(fg_dark, RgbColor::from_hex(0x16181D));

        // Dark blue cursor on white background -> white background is high contrast.
        let fg_light =
            contrasting_cursor_fg(RgbColor::from_hex(0x0969DA), RgbColor::from_hex(0xFFFFFF));
        assert_eq!(fg_light, RgbColor::from_hex(0xFFFFFF));

        // Medium cursor near background luminance -> falls back to crisp white or near-black.
        let fg_fallback =
            contrasting_cursor_fg(RgbColor::from_hex(0x1D4ED8), RgbColor::from_hex(0x1E293B));
        assert_eq!(fg_fallback, RgbColor::from_hex(0xFFFFFF));
    }

    #[test]
    fn row_timestamp_formats_in_system_local_timezone() {
        let sample_ms: u64 = 1_700_000_000_000;
        let expected = Local
            .timestamp_millis_opt(sample_ms as i64)
            .single()
            .unwrap()
            .format("%H:%M:%S")
            .to_string();
        assert_eq!(format_local_row_timestamp(sample_ms), expected);
    }

    #[test]
    fn hit_testing_and_ime_bounds_share_the_snapped_grid_at_both_scales() {
        for scale in [1.0_f32, 2.0] {
            for multiplier in [0.75_f32, 1.0, 1.2, 1.5] {
                let metrics = TerminalLayoutMetrics {
                    bounds: Bounds {
                        origin: point(px(3.25), px(5.375)),
                        size: size(px(800.0), px(480.0)),
                    },
                    cell_width: px((8.4 * multiplier * scale).round() / scale),
                    line_height: px((17.25 * scale).round() / scale),
                    padding_px: 6.4,
                    scale_factor: scale,
                    ..Default::default()
                };
                let origin = metrics.grid_origin();
                assert_eq!((f32::from(origin.x) * scale).fract(), 0.0);
                assert_eq!((f32::from(origin.y) * scale).fract(), 0.0);
                for row in [0, 1, 23] {
                    for column in [0, 1, 10, 79] {
                        let bounds = metrics.cell_bounds(row, column);
                        let center = point(
                            bounds.origin.x + bounds.size.width / 2.0,
                            bounds.origin.y + bounds.size.height / 2.0,
                        );
                        assert_eq!(metrics.point_to_cell(center), (row, column));
                    }
                }
            }
        }
    }
}
