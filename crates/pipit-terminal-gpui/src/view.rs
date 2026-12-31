use std::collections::HashMap;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{ActiveTheme, Icon, IconName, Sizable, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use parking_lot::RwLock;
use pipit_core::{
    AppSettings, BellMode, MiddleClickAction, OptionAsMeta, ResolvedLanguage, RightClickAction,
    SessionId, SessionKind, SessionRegistry, TerminalCursorStyle,
};
use pipit_terminal::{
    CursorStyle as TermCursorStyle, KeyCode, Modifiers as TermModifiers, MouseAction,
    MouseButton as TermMouseButton, RenderSnapshot, SelectionKind, TerminalEvent, TerminalSession,
    encode_key, encode_mouse, encode_paste,
};
use pipit_ui_controls::Button;

use crate::element::{SCROLLBAR_LANE_PX, TerminalElement, TerminalLayoutMetrics};
use crate::grid::{
    TerminalFontGrid, load_font_grid, preedit_column_for_utf16, preedit_utf16_for_column,
};
use crate::local_shell::{CommandHistory, Shell, image_as_shell_path};
use crate::url::{HoveredLink, LinkTarget, link_at};
use pipit_core::command_history::{
    HistoryScope, HistorySnapshot, SuggestionQuery, SuggestionSnapshot, SuggestionSource,
    query_suggestions,
};
use pipit_core::session_history::ConnectionAttempt;

/// Minimum interval between GPUI redraws (~120Hz cap).
const FRAME_THROTTLE: Duration = Duration::from_millis(8);
const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(530);

fn suggestion_shortcut(key: &Keystroke) -> bool {
    key.key == "space"
        && key.modifiers.control
        && key.modifiers.shift
        && !key.modifiers.alt
        && !key.modifiers.platform
}

fn suggestion_preview(text: &str) -> (String, usize) {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let content = normalized.strip_suffix('\n').unwrap_or(&normalized);
    let lines = content.split('\n').collect::<Vec<_>>();
    let first = lines
        .iter()
        .find(|line| !line.trim().is_empty())
        .copied()
        .unwrap_or("");
    let count = lines.len();
    (
        if count > 1 {
            format!("{first}…")
        } else {
            first.to_owned()
        },
        count,
    )
}

/// Keeps the candidate overlay in its pane and outside the input row.
pub fn suggestion_popup_bounds(
    width: f32,
    height: f32,
    cursor_x: f32,
    cursor_y: f32,
    line_height: f32,
    desired_height: f32,
) -> Option<(f32, f32, f32, f32)> {
    if width < 80. || height < 60. {
        return None;
    }
    let popup_width = width.min(460.) - 12.;
    let below = (height - cursor_y - line_height - 6.).max(0.);
    let above = (cursor_y - 6.).max(0.);
    let downward = below >= desired_height || below >= above;
    let popup_height = desired_height.min(if downward { below } else { above });
    if popup_height < 30. {
        return None;
    }
    let top = if downward {
        cursor_y + line_height + 2.
    } else {
        cursor_y - popup_height - 2.
    };
    Some((
        cursor_x.clamp(6., (width - popup_width - 6.).max(6.)),
        top,
        popup_width,
        popup_height,
    ))
}

/// Shared set of `SessionId`s currently participating in multi-pane Broadcast Input.
pub type BroadcastTargets = Arc<RwLock<HashSet<SessionId>>>;
pub type SharedSnippetIndex = Arc<RwLock<pipit_core::SnippetTriggerIndex>>;
pub type SharedHistorySnapshot = Arc<RwLock<Option<HistorySnapshot>>>;

#[derive(Clone)]
struct DisplayedSuggestions {
    context: pipit_terminal::ShellInputContext,
    attempt: ConnectionAttempt,
    runtime: Arc<TerminalSession>,
    snapshot: SuggestionSnapshot,
}

#[derive(Debug, Clone)]
pub struct SnippetExpansionRequest {
    pub session_id: SessionId,
    pub context: pipit_terminal::ShellInputContext,
    pub range: Range<usize>,
    pub snippet_id: uuid::Uuid,
    pub snippet_revision: u64,
    pub index_version: u64,
    pub connection_attempt: Option<ConnectionAttempt>,
    pub runtime: std::sync::Weak<TerminalSession>,
}

/// Write `bytes` to either the single `source_session_id` or to all active `SessionKind::Terminal`
/// targets in `broadcast_targets` when `source_session_id` is part of an active broadcast group.
/// Strictly excludes `SessionKind::Desktop` sessions.
pub fn dispatch_broadcast_bytes(
    source_session_id: SessionId,
    bytes: &[u8],
    registry: &SessionRegistry,
    broadcast_targets: Option<&BroadcastTargets>,
) -> usize {
    let target_ids: Vec<SessionId> = if let Some(bt) = broadcast_targets {
        let guard = bt.read();
        if guard.len() >= 2 && guard.contains(&source_session_id) {
            guard.iter().copied().collect()
        } else {
            vec![source_session_id]
        }
    } else {
        vec![source_session_id]
    };

    let mut delivered = 0usize;
    let broadcast = target_ids.len() >= 2;
    for sid in target_ids {
        if let Some(handle) = registry.get(sid)
            && handle.kind() == SessionKind::Terminal
            && handle.metadata().state == pipit_core::SessionState::Running
            && let Some(ts) = handle.runtime_as::<TerminalSession>()
        {
            let result = if broadcast {
                ts.invalidate_shell_input();
                ts.write(bytes)
            } else {
                ts.write_input(bytes)
            };
            if result.is_err() {
                continue;
            }
            ts.engine().clear_selection();
            ts.mark_dirty();
            delivered += 1;
        }
    }
    delivered
}

/// Events emitted by `TerminalView` up to `SessionPanel` / `AppShell`.
#[derive(Debug, Clone)]
pub enum TerminalViewEvent {
    SuggestionFailed(String),
    ConfirmSnippetLines(SnippetExpansionRequest),
    SnippetUsed {
        vault_id: uuid::Uuid,
        snippet_id: uuid::Uuid,
    },
    UserActivity(SessionId),
    ConfirmMultilinePaste {
        session_id: SessionId,
        text: String,
        line_count: usize,
    },
    ContextMenuRequested {
        session_id: SessionId,
        position: Point<Pixels>,
        block_id: Option<u64>,
    },
    ActionLinkRequested {
        session_id: SessionId,
        position: Point<Pixels>,
        target: LinkTarget,
    },
    ClipboardImageFailed(String),
    StageSnippet(SnippetExpansionRequest),
}

/// Returns `true` when clipboard text contains multiple lines (CR/LF characters).
pub fn is_multiline_paste(text: &str) -> bool {
    text.contains('\n') || text.contains('\r')
}

/// Count logical lines in a paste payload (at least 1 for non-empty text).
pub fn count_paste_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.lines().count().max(1)
}

/// Compute effective terminal font size from global base size + per-pane zoom offset.
pub fn compute_effective_font_size(base_font_size: f32, zoom_offset: f32) -> f32 {
    (base_font_size + zoom_offset).clamp(AppSettings::MIN_FONT_SIZE, AppSettings::MAX_FONT_SIZE)
}

fn map_cursor_style(style: TerminalCursorStyle) -> TermCursorStyle {
    match style {
        TerminalCursorStyle::Block => TermCursorStyle::Block,
        TerminalCursorStyle::Beam => TermCursorStyle::Beam,
        TerminalCursorStyle::Underline => TermCursorStyle::Underline,
    }
}

/// GPUI view entity bound to a `SessionId` resolved from `SessionRegistry`.
///
/// Unmounting or relocating `TerminalView` across split panes NEVER disconnects the
/// underlying `TerminalSession` owned by `SessionRegistry`.
pub struct TerminalView {
    session_id: SessionId,
    registry: Arc<SessionRegistry>,
    offline_engine: Option<Arc<pipit_terminal::TerminalEngine>>,
    focus_handle: FocusHandle,
    font_family: SharedString,
    font_grid_cache: Option<(SharedString, Pixels, u64, TerminalFontGrid)>,
    language: ResolvedLanguage,
    base_font_size: f32,
    zoom_offset: f32,
    line_height_multiplier: f32,
    cell_width_multiplier: f32,
    terminal_padding_px: f32,
    typography_preview: bool,
    font_ligatures: bool,
    timestamps: bool,
    pub(crate) show_command_blocks: bool,
    zebra_stripes: bool,
    background_alpha: f32,
    local_history_suggestions: bool,
    paste_local_images_as_paths: bool,
    history: CommandHistory,
    command_navigation: Option<u64>,
    inline_textures: HashMap<u64, Arc<RenderImage>>,
    clipboard_image_directory: Option<tempfile::TempDir>,
    cursor_blink: bool,
    cursor_blink_visible: bool,
    cursor_blink_focused: bool,
    bell_mode: BellMode,
    bell_flash: bool,
    copy_on_select: bool,
    middle_click_action: MiddleClickAction,
    right_click_action: RightClickAction,
    multiline_paste_guard: bool,
    paste_line_delay_ms: u64,
    cmd_click_urls: bool,
    option_as_meta: OptionAsMeta,
    layout_metrics: TerminalLayoutMetrics,
    ime_preedit: Option<String>,
    dragging_selection: bool,
    scrollbar_hovered: bool,
    scrollbar_drag: Option<f32>,
    scroll_accumulator: ScrollAccumulator,
    defer_resize: bool,
    hovered_link: Option<HoveredLink>,
    last_hover_cell: Option<(usize, usize)>,
    broadcast_targets: Option<BroadcastTargets>,
    snippet_index: Option<SharedSnippetIndex>,
    command_history: Option<SharedHistorySnapshot>,
    history_scope: Option<HistoryScope>,
    history_attempt: Option<ConnectionAttempt>,
    history_vault_id: uuid::Uuid,
    command_suggestions: bool,
    suggestions: Option<DisplayedSuggestions>,
    selected_suggestion: Option<usize>,
    suggestion_selection_invalidated: bool,
    suggestion_scroll: ScrollHandle,
    dismissed_suggestions: Option<pipit_terminal::ShellInputContext>,
    _wake_task: Task<()>,
    _blink_task: Task<()>,
    _bell_task: Task<()>,
    _paste_task: Option<Task<()>>,
    _tab_interceptor: Subscription,
}

impl EventEmitter<TerminalViewEvent> for TerminalView {}

impl TerminalView {
    pub fn new(
        session_id: SessionId,
        registry: Arc<SessionRegistry>,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        // Root's focus-navigation Tab binding runs before ordinary key listeners.
        // Intercept only the focused terminal's unmodified Tab, then reuse its
        // original encoding path for every state that cannot safely expand.
        let tab_view = cx.entity().downgrade();
        let tab_focus = focus_handle.clone();
        let tab_interceptor = cx.intercept_keystrokes({
            let view = tab_view;
            let focus = tab_focus;
            move |event, window, cx| {
                if event.keystroke.key == "tab"
                    && event.keystroke.modifiers == gpui_kit::Modifiers::default()
                    && focus.is_focused(window)
                {
                    let _ = view.update(cx, |view, cx| {
                        view.handle_key_down(
                            &KeyDownEvent {
                                keystroke: event.keystroke.clone(),
                                is_held: false,
                                prefer_character_input: false,
                            },
                            window,
                            cx,
                        )
                    });
                }
            }
        });

        // Resolve coalesced 1-slot wake receiver from SessionRegistry and spawn 120Hz throttled observer.
        let wake_rx = registry
            .get(session_id)
            .and_then(|h| h.runtime_as::<TerminalSession>())
            .map(|s| s.wake_receiver());

        let wake_task = cx.spawn(async move |this, cx| {
            let Some(rx) = wake_rx else {
                return;
            };
            while rx.recv().await.is_ok() {
                let alive = this.update(cx, |view, cx| {
                    if view.session().is_some_and(|session| session.take_dirty()) {
                        view.invalidate_hovered_link();
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
                cx.background_executor().timer(FRAME_THROTTLE).await;
            }
        });

        let bell_rx = registry
            .get(session_id)
            .and_then(|h| h.runtime_as::<TerminalSession>())
            .map(|s| s.engine().subscribe_events());

        let bell_task = cx.spawn(async move |this, cx| {
            let Some(mut rx) = bell_rx else {
                return;
            };
            loop {
                match rx.recv().await {
                    Ok(TerminalEvent::Bell) => {
                        let should_flash = this
                            .update(cx, |view, cx| {
                                if view.bell_mode == BellMode::Visual {
                                    view.bell_flash = true;
                                    cx.notify();
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if should_flash {
                            cx.background_executor()
                                .timer(Duration::from_millis(140))
                                .await;
                            if this
                                .update(cx, |view, cx| {
                                    view.bell_flash = false;
                                    cx.notify();
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(err) if err.to_string().contains("lagged") => continue,
                    Err(_) => break,
                }
            }
        });

        let blink_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CURSOR_BLINK_INTERVAL).await;
                let alive = this.update(cx, |view, cx| {
                    if view.cursor_blink && view.cursor_blink_focused {
                        view.cursor_blink_visible = !view.cursor_blink_visible;
                        cx.notify();
                    } else if !view.cursor_blink_visible {
                        view.cursor_blink_visible = true;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        if let Some(session) = registry
            .get(session_id)
            .and_then(|h| h.runtime_as::<TerminalSession>())
        {
            session
                .engine()
                .set_cursor_style_override(Some(map_cursor_style(settings.cursor_style)));
            session
                .engine()
                .set_allow_osc52(settings.allow_osc52_clipboard);
        }

        Self {
            session_id,
            registry,
            offline_engine: None,
            focus_handle,
            font_family: SharedString::from(settings.font_family.clone()),
            font_grid_cache: None,
            language: settings.language.resolve(),
            base_font_size: settings.font_size,
            zoom_offset: 0.0,
            line_height_multiplier: settings.line_height_multiplier,
            cell_width_multiplier: settings.cell_width_multiplier,
            terminal_padding_px: settings.terminal_padding_px,
            typography_preview: false,
            font_ligatures: settings.font_ligatures,
            timestamps: settings.terminal_timestamps,
            show_command_blocks: settings.shell_command_blocks,
            zebra_stripes: settings.terminal_zebra_stripes,
            background_alpha: 1.0,
            local_history_suggestions: settings.local_history_suggestions,
            paste_local_images_as_paths: settings.paste_local_images_as_paths,
            history: CommandHistory::default(),
            command_navigation: None,
            inline_textures: HashMap::new(),
            clipboard_image_directory: None,
            cursor_blink: settings.cursor_blink,
            cursor_blink_visible: true,
            bell_mode: settings.bell_mode,
            cursor_blink_focused: false,
            bell_flash: false,
            copy_on_select: settings.copy_on_select,
            middle_click_action: settings.middle_click_action,
            right_click_action: settings.right_click_action,
            multiline_paste_guard: settings.multiline_paste_guard,
            paste_line_delay_ms: settings.paste_line_delay_ms,
            cmd_click_urls: settings.cmd_click_urls,
            option_as_meta: settings.option_as_meta,
            layout_metrics: TerminalLayoutMetrics::default(),
            ime_preedit: None,
            dragging_selection: false,
            scrollbar_hovered: false,
            scrollbar_drag: None,
            scroll_accumulator: ScrollAccumulator::default(),
            defer_resize: false,
            hovered_link: None,
            last_hover_cell: None,
            broadcast_targets: None,
            snippet_index: None,
            command_history: None,
            history_scope: None,
            history_attempt: None,
            history_vault_id: uuid::Uuid::nil(),
            command_suggestions: settings.session_history.show_suggestions,
            suggestions: None,
            selected_suggestion: None,
            suggestion_selection_invalidated: false,
            suggestion_scroll: ScrollHandle::new(),
            dismissed_suggestions: None,
            _wake_task: wake_task,
            _blink_task: blink_task,
            _bell_task: bell_task,
            _paste_task: None,
            _tab_interceptor: tab_interceptor,
        }
    }

    /// Temporarily pause PTY/SSH resize requests during interactive pane dragging.
    pub fn set_defer_resize(&mut self, defer: bool, cx: &mut Context<Self>) {
        if self.defer_resize != defer {
            self.defer_resize = defer;
            if !defer {
                cx.notify();
            }
        }
    }

    /// Hot-reload rendering and interaction settings live without disconnecting the session.
    pub fn apply_settings(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        self.font_grid_cache = None;
        self.language = settings.language.resolve();
        self.font_family = SharedString::from(settings.font_family.clone());
        self.base_font_size = settings.font_size;
        self.line_height_multiplier = settings.line_height_multiplier;
        self.cell_width_multiplier = settings.cell_width_multiplier;
        self.terminal_padding_px = settings.terminal_padding_px;
        self.font_ligatures = settings.font_ligatures;
        self.timestamps = settings.terminal_timestamps;
        self.show_command_blocks = settings.shell_command_blocks;
        self.zebra_stripes = settings.terminal_zebra_stripes;
        self.background_alpha = 1.0;
        self.paste_local_images_as_paths = settings.paste_local_images_as_paths;
        if self.local_history_suggestions && !settings.local_history_suggestions {
            self.history = CommandHistory::default();
        }
        self.local_history_suggestions = settings.local_history_suggestions;
        self.command_suggestions = settings.session_history.show_suggestions;
        if !self.command_suggestions {
            self.suggestions = None;
            self.selected_suggestion = None;
            self.suggestion_selection_invalidated = false;
        }
        self.cursor_blink = settings.cursor_blink;
        if !self.cursor_blink {
            self.cursor_blink_visible = true;
        }
        self.bell_mode = settings.bell_mode;
        if self.bell_mode != BellMode::Visual && self.bell_flash {
            self.bell_flash = false;
        }
        self.copy_on_select = settings.copy_on_select;
        self.middle_click_action = settings.middle_click_action;
        self.right_click_action = settings.right_click_action;
        self.multiline_paste_guard = settings.multiline_paste_guard;
        self.paste_line_delay_ms = settings.paste_line_delay_ms;
        self.cmd_click_urls = settings.cmd_click_urls;
        self.option_as_meta = settings.option_as_meta;

        if let Some(session) = self.session() {
            session.engine().set_timestamp_rows(self.timestamps);
            session
                .engine()
                .set_cursor_style_override(Some(map_cursor_style(settings.cursor_style)));
            session
                .engine()
                .set_allow_osc52(settings.allow_osc52_clipboard);
            session.mark_dirty();
        }
        cx.notify();
    }

    pub fn set_broadcast_targets(&mut self, targets: BroadcastTargets) {
        self.broadcast_targets = Some(targets);
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn new_offline(
        engine: Arc<pipit_terminal::TerminalEngine>,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new(
            SessionId::new(),
            Arc::new(SessionRegistry::new()),
            settings,
            cx,
        );
        view.offline_engine = Some(engine);
        view.copy_on_select = false;
        view.cmd_click_urls = false;
        view.local_history_suggestions = false;
        view.cursor_blink = false;
        view
    }

    /// Isolated, noninteractive Preferences preview using the production grid.
    pub fn new_typography_preview(
        engine: Arc<pipit_terminal::TerminalEngine>,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new_offline(engine, settings, cx);
        view.typography_preview = true;
        view
    }

    pub fn set_offline_engine(
        &mut self,
        engine: Arc<pipit_terminal::TerminalEngine>,
        cx: &mut Context<Self>,
    ) {
        if self.offline_engine.is_some() {
            self.offline_engine = Some(engine);
            cx.notify();
        }
    }

    pub fn engine(&self) -> Option<Arc<pipit_terminal::TerminalEngine>> {
        self.offline_engine
            .clone()
            .or_else(|| self.session().map(|session| session.engine().clone()))
    }

    pub fn session(&self) -> Option<Arc<TerminalSession>> {
        self.registry
            .get(self.session_id)
            .and_then(|h| h.runtime_as::<TerminalSession>())
    }

    pub fn set_layout_metrics(&mut self, metrics: TerminalLayoutMetrics) {
        self.layout_metrics = metrics;
        if metrics.scrollbar.is_none() {
            self.scrollbar_hovered = false;
            // Keep capture until release even if a remote app switches screens
            // mid-drag; otherwise its release would become a terminal report.
        }
    }

    pub(crate) fn scrollbar_active(&self) -> bool {
        self.scrollbar_hovered || self.scrollbar_drag.is_some()
    }

    fn scrollbar_at(&self, position: Point<Pixels>) -> bool {
        self.layout_metrics
            .scrollbar
            .is_some_and(|bar| bar.track.contains(&position))
            && self
                .engine()
                .is_some_and(|engine| !engine.modes().alt_screen)
    }

    fn invalidate_hovered_link(&mut self) -> bool {
        self.last_hover_cell = None;
        self.hovered_link.take().is_some()
    }

    fn scroll_to_pointer(&mut self, position: Point<Pixels>, grab_offset: f32) {
        let Some(engine) = self.engine() else {
            return;
        };
        let (history_size, rows, display_offset, alt_screen) = engine.scroll_metrics();
        if alt_screen {
            return;
        }
        // Rebuild from current history, since output may have arrived mid-drag.
        let Some(bar) = crate::element::TerminalScrollbar::new(
            self.layout_metrics.bounds,
            self.layout_metrics.padding_px,
            history_size,
            rows,
            display_offset,
            false,
        ) else {
            return;
        };
        let target = bar.offset_for_pointer(position.y, grab_offset);
        let delta =
            (target as i64 - display_offset as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        engine.scroll_display(delta);
        self.invalidate_hovered_link();
    }

    pub(crate) fn handle_scrollbar_drag(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(grab) = self.scrollbar_drag else {
            return false;
        };
        if event.pressed_button == Some(gpui_kit::MouseButton::Left) {
            self.scroll_to_pointer(event.position, grab);
        } else {
            self.scrollbar_drag = None;
        }
        cx.notify();
        cx.stop_propagation();
        true
    }

    pub(crate) fn finish_scrollbar_drag(
        &mut self,
        event: &MouseUpEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.button != gpui_kit::MouseButton::Left || self.scrollbar_drag.is_none() {
            return false;
        }
        let grab = self.scrollbar_drag.take().unwrap();
        self.scroll_to_pointer(event.position, grab);
        self.scrollbar_hovered = self.scrollbar_at(event.position);
        cx.notify();
        cx.stop_propagation();
        true
    }

    pub(crate) fn layout_metrics(&self) -> TerminalLayoutMetrics {
        self.layout_metrics
    }

    pub(crate) fn font_grid(
        &mut self,
        family: &SharedString,
        font_size: Pixels,
        window: &Window,
        cx: &App,
    ) -> TerminalFontGrid {
        let generation = crate::fonts::font_generation();
        if let Some((cached_family, cached_size, cached_generation, grid)) = &self.font_grid_cache
            && cached_family == family
            && *cached_size == font_size
            && *cached_generation == generation
        {
            return grid.clone();
        }
        let mut grid = load_font_grid(family, font_size, window, cx);
        grid.raw_cell_width *= self.cell_width_multiplier;
        self.font_grid_cache = Some((family.clone(), font_size, generation, grid.clone()));
        grid
    }

    pub fn font_size(&self) -> f32 {
        compute_effective_font_size(self.base_font_size, self.zoom_offset)
    }

    pub fn zoom_offset(&self) -> f32 {
        self.zoom_offset
    }

    pub fn set_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let clamped = size.clamp(AppSettings::MIN_FONT_SIZE, AppSettings::MAX_FONT_SIZE);
        self.zoom_offset = clamped - self.base_font_size;
        cx.notify();
    }

    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        let next = compute_effective_font_size(self.base_font_size, self.zoom_offset + 1.0);
        self.zoom_offset = next - self.base_font_size;
        cx.notify();
    }

    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        let next = compute_effective_font_size(self.base_font_size, self.zoom_offset - 1.0);
        self.zoom_offset = next - self.base_font_size;
        cx.notify();
    }

    pub fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        self.zoom_offset = 0.0;
        cx.notify();
    }

    pub fn clear_scrollback(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.session() {
            session.engine().clear_scrollback();
            session.mark_dirty();
            self.invalidate_hovered_link();
            cx.notify();
        }
    }

    /// Copy active selection to the system clipboard.
    pub(crate) fn inline_textures(
        &mut self,
        snapshot: &RenderSnapshot,
        window: &mut Window,
    ) -> Vec<(pipit_terminal::InlinePlacement, Arc<RenderImage>)> {
        self.inline_textures.retain(|id, texture| {
            if snapshot.cached_image_ids.binary_search(id).is_ok() {
                return true;
            }
            let _ = window.drop_image(Arc::clone(texture));
            false
        });
        snapshot
            .inline_images
            .iter()
            .filter_map(|item| {
                let frame = &item.image;
                if !self.inline_textures.contains_key(&frame.id) {
                    let pixels =
                        image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra.clone())?;
                    self.inline_textures.insert(
                        frame.id,
                        Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])),
                    );
                }
                Some((
                    item.clone(),
                    Arc::clone(self.inline_textures.get(&frame.id)?),
                ))
            })
            .collect()
    }

    pub fn copy_selection(&self, cx: &mut Context<Self>) -> bool {
        let Some(engine) = self.engine() else {
            return false;
        };
        if let Some(text) = engine.selected_text()
            && !text.is_empty()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            return true;
        }
        false
    }

    /// Paste from system clipboard into the session transport (honoring multi-line paste guard).
    pub fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        if let Some(text) = item.text().filter(|text| !text.is_empty()) {
            if self.multiline_paste_guard && is_multiline_paste(&text) {
                let line_count = count_paste_lines(&text);
                cx.emit(TerminalViewEvent::ConfirmMultilinePaste {
                    session_id: self.session_id,
                    text,
                    line_count,
                });
                return;
            }
            self.paste_text_confirmed(&text, cx);
        } else if self.paste_local_images_as_paths
            && let Some(session) = self.session()
            && let Some(shell) = session
                .transport()
                .local_shell_program()
                .and_then(Shell::from_program)
            && session.transport().local_shell_is_foreground()
            && !session.engine().modes().alt_screen
            && let Some(ClipboardEntry::Image(image)) = item
                .entries
                .iter()
                .find(|entry| matches!(entry, ClipboardEntry::Image(_)))
        {
            match image_as_shell_path(&mut self.clipboard_image_directory, image, shell) {
                Ok(path) => {
                    self.history.invalidate();
                    let _ = session.write_input(&encode_paste(&path, session.engine().modes()));
                    session.mark_dirty();
                }
                Err(error) => {
                    cx.emit(TerminalViewEvent::ClipboardImageFailed(error.to_string()));
                }
            }
        }
    }

    /// Deliver an already-approved paste payload (optionally paced line-by-line when `paste_line_delay_ms > 0`).
    pub fn paste_text_confirmed(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(session) = self.session() else {
            return;
        };
        if text.ends_with(['\r', '\n']) {
            self.history.reset_line();
        } else {
            self.history.invalidate();
        }
        let delay_ms = self.paste_line_delay_ms;
        let sid = self.session_id;
        let reg = Arc::clone(&self.registry);
        let bt = self.broadcast_targets.clone();
        if delay_ms > 0 && is_multiline_paste(text) {
            let bracketed = session.engine().modes().bracketed_paste;
            let sanitized = if bracketed {
                let mut clean = text.to_owned();
                while clean.contains("\x1b[201~") || clean.contains("\u{9b}201~") {
                    clean = clean.replace("\x1b[201~", "").replace("\u{9b}201~", "");
                }
                clean
            } else {
                text.to_owned()
            };
            let lines: Vec<String> = sanitized
                .split_inclusive('\n')
                .map(|s| s.to_string())
                .collect();
            self._paste_task = Some(cx.spawn(async move |_this, cx| {
                struct BracketedPasteGuard {
                    active: bool,
                    sid: SessionId,
                    reg: Arc<SessionRegistry>,
                    bt: Option<BroadcastTargets>,
                }
                impl Drop for BracketedPasteGuard {
                    fn drop(&mut self) {
                        if self.active {
                            let _ = dispatch_broadcast_bytes(
                                self.sid,
                                b"\x1b[201~",
                                &self.reg,
                                self.bt.as_ref(),
                            );
                        }
                    }
                }
                if bracketed && dispatch_broadcast_bytes(sid, b"\x1b[200~", &reg, bt.as_ref()) == 0
                {
                    return;
                }
                let mut guard = BracketedPasteGuard {
                    active: bracketed,
                    sid,
                    reg: Arc::clone(&reg),
                    bt: bt.clone(),
                };
                for chunk in lines {
                    if dispatch_broadcast_bytes(sid, chunk.as_bytes(), &reg, bt.as_ref()) == 0 {
                        guard.active = false;
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(delay_ms))
                        .await;
                }
                if guard.active {
                    guard.active = false;
                    let _ = dispatch_broadcast_bytes(sid, b"\x1b[201~", &reg, bt.as_ref());
                }
            }));
            return;
        }
        let modes = session.engine().modes();
        let payload = encode_paste(text, modes);
        dispatch_broadcast_bytes(sid, &payload, &reg, bt.as_ref());
    }

    fn history_shell(&self, session: &TerminalSession) -> Option<Shell> {
        if !self.local_history_suggestions || self.ime_preedit.is_some() {
            return None;
        }
        if self.broadcast_targets.as_ref().is_some_and(|targets| {
            let targets = targets.read();
            targets.len() >= 2 && targets.contains(&self.session_id)
        }) || !session.transport().local_shell_is_foreground()
        {
            return None;
        }
        session
            .transport()
            .local_shell_program()
            .and_then(Shell::from_program)
    }

    pub(crate) fn history_suggestion(
        &mut self,
        session: &TerminalSession,
        snapshot: &pipit_terminal::RenderSnapshot,
    ) -> Option<String> {
        if self.history_shell(session).is_some() {
            self.history.refresh(snapshot);
        }
        if let Some(suggestions) = &self.suggestions {
            if suggestions.context == session.editable_input_context()?
                && !suggestions.snapshot.candidates.is_empty()
            {
                return suggestions
                    .snapshot
                    .ghost_suffix(&suggestions.context.text)
                    .filter(|_| self.selected_suggestion.is_none())
                    .map(str::to_owned);
            }
        }
        self.history_shell(session)?;
        self.history.suggestion(snapshot).map(str::to_owned)
    }

    pub fn search(
        &self,
        query: &str,
        case_sensitive: bool,
        use_regex: bool,
        cx: &mut Context<Self>,
    ) -> (usize, Option<usize>) {
        let Some(session) = self.session() else {
            return (0, None);
        };
        let res = session.engine().search(query, case_sensitive, use_regex);
        cx.notify();
        res
    }

    pub fn next_match(&mut self, cx: &mut Context<Self>) -> Option<(usize, usize)> {
        let session = self.session()?;
        let (_, idx, total, _) = session.engine().next_match()?;
        self.invalidate_hovered_link();
        cx.notify();
        Some((idx, total))
    }

    pub fn prev_match(&mut self, cx: &mut Context<Self>) -> Option<(usize, usize)> {
        let session = self.session()?;
        let (_, idx, total, _) = session.engine().prev_match()?;
        self.invalidate_hovered_link();
        cx.notify();
        Some((idx, total))
    }

    pub fn clear_search(&self, cx: &mut Context<Self>) {
        if let Some(session) = self.session() {
            session.engine().clear_search();
            cx.notify();
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(engine) = &self.offline_engine {
            let ks = &event.keystroke;
            if (ks.modifiers.platform || ks.modifiers.control && ks.modifiers.shift)
                && ks.key == "c"
            {
                self.copy_selection(cx);
            } else {
                match ks.key.as_str() {
                    "pageup" => engine.scroll_display(20),
                    "pagedown" => engine.scroll_display(-20),
                    "home" => engine.scroll_display(i32::MAX),
                    "end" => engine.scroll_to_bottom(),
                    _ => {}
                }
            }
            cx.notify();
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        // Suppress raw key-down forwarding while macOS IME composition is active
        // so Pinyin/Kana/Hangul characters are not double-sent before commit.
        if self.ime_preedit.is_some() {
            return;
        }

        let ks = &event.keystroke;
        if suggestion_shortcut(ks) {
            self.dismissed_suggestions = None;
            self.suggestion_selection_invalidated = false;
            self.refresh_suggestions();
            if self.suggestions.is_some() {
                self.selected_suggestion = Some(0);
                self.suggestion_scroll.scroll_to_item(0);
            }
            cx.notify();
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        // Enter accepts only the item the user selected, even if its snapshot
        // was revoked since the last frame. A canceled fill must never send Enter.
        if ks.modifiers == gpui_kit::Modifiers::default()
            && ks.key == "enter"
            && (self.selected_suggestion.is_some() || self.suggestion_selection_invalidated)
        {
            if let Some((index, display)) = self.selected_suggestion.zip(self.suggestions.clone()) {
                self.apply_suggestion(index, &display, cx);
            }
            self.suggestions = None;
            self.selected_suggestion = None;
            self.suggestion_selection_invalidated = false;
            cx.notify();
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        self.refresh_suggestions();
        if self.route_suggestion_key(event, window, cx) {
            return;
        }
        if self.show_command_blocks
            && ks.modifiers.alt
            && ks.modifiers.shift
            && !ks.modifiers.control
            && !ks.modifiers.platform
            && matches!(ks.key.as_str(), "up" | "down")
            && let Some(session) = self.session()
            && let Some(id) = session
                .engine()
                .jump_command_block(ks.key == "up", self.command_navigation)
        {
            self.command_navigation = Some(id);
            self.invalidate_hovered_link();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        self.command_navigation = None;

        // Handle platform-native clipboard shortcuts directly on focused TerminalView:
        // - macOS: Cmd+C / Cmd+V (other Cmd+* shortcuts bubble up to workspace keybindings)
        // - Windows/Linux: Ctrl+Shift+C / Ctrl+Shift+V (leaving plain Ctrl+C as 0x03 SIGINT)
        #[cfg(target_os = "macos")]
        if ks.modifiers.platform {
            match ks.key.as_str() {
                "c" => {
                    if self.copy_selection(cx) {
                        cx.stop_propagation();
                    }
                    return;
                }
                "v" => {
                    self.paste_clipboard(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {
                    // Let workspace shortcuts (Cmd+T, Cmd+D, Cmd+W, Cmd+F, Cmd+=/-, Cmd+B) bubble up.
                    return;
                }
            }
        }

        #[cfg(not(target_os = "macos"))]
        if ks.modifiers.control && ks.modifiers.shift && !ks.modifiers.alt && !ks.modifiers.platform
        {
            match ks.key.to_ascii_lowercase().as_str() {
                "c" => {
                    if self.copy_selection(cx) {
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                    return;
                }
                "v" => {
                    self.paste_clipboard(cx);
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                _ => {
                    // Let Windows Terminal-style workspace shortcuts (Ctrl+Shift+T/W/D/F/K/P/B/S/R/L/I) bubble up.
                    return;
                }
            }
        }

        let Some(session) = self.session() else {
            return;
        };

        // For printable text without Ctrl/Alt-Meta, let macOS EntityInputHandler deliver it
        // cleanly (so dead keys and IME work natively!). Only intercept special keys and Ctrl/Alt combos here.
        let term_mods = gpui_to_term_modifiers(ks.modifiers);
        let alt_is_meta = term_mods.alt
            && matches!(
                self.option_as_meta,
                OptionAsMeta::LeftOnly | OptionAsMeta::Both
            );

        if let Some(code) = gpui_key_to_term_key(ks, term_mods.ctrl || alt_is_meta) {
            if code == KeyCode::Tab
                && ks.modifiers == gpui_kit::Modifiers::default()
                && self.try_expand_snippet(&session, cx)
            {
                cx.stop_propagation();
                window.prevent_default();
                return;
            }
            let modes = session.engine().modes();
            if let Some(bytes) = encode_key(&code, term_mods, modes, self.option_as_meta) {
                if let Some(shell) = self.history_shell(&session) {
                    let screen = session.engine().snapshot(true);
                    self.history.refresh(&screen);
                    match (&code, term_mods) {
                        (KeyCode::Right, mods) if mods == TermModifiers::default() => {
                            if let Some(suffix) =
                                self.history.suggestion(&screen).map(str::to_owned)
                                && session.write_input(suffix.as_bytes()).is_ok()
                            {
                                self.history.accept(&suffix);
                                session.mark_dirty();
                                cx.stop_propagation();
                                window.prevent_default();
                                return;
                            }
                            self.history.invalidate();
                        }
                        (KeyCode::Enter, mods) if mods == TermModifiers::default() => {
                            self.history.submit(&screen);
                        }
                        (KeyCode::Backspace, mods) if mods == TermModifiers::default() => {
                            self.history.backspace()
                        }
                        (KeyCode::Char('c' | 'u'), mods) if mods.ctrl => self.history.reset_line(),
                        (KeyCode::Tab | KeyCode::Up | KeyCode::Down, mods)
                            if mods == TermModifiers::default() =>
                        {
                            self.history.shell_edit(&screen, shell);
                        }
                        _ => self.history.invalidate(),
                    }
                } else {
                    self.history.reset_line();
                }
                if dispatch_broadcast_bytes(
                    self.session_id,
                    &bytes,
                    &self.registry,
                    self.broadcast_targets.as_ref(),
                ) > 0
                {
                    cx.emit(TerminalViewEvent::UserActivity(self.session_id));
                }
                cx.stop_propagation();
                window.prevent_default();
            }
        }
    }

    pub fn set_snippet_index(&mut self, index: SharedSnippetIndex, cx: &mut Context<Self>) {
        self.snippet_index = Some(index);
        cx.notify();
    }

    pub fn set_command_history(
        &mut self,
        history: SharedHistorySnapshot,
        scope: Option<HistoryScope>,
        attempt: ConnectionAttempt,
        vault_id: uuid::Uuid,
        cx: &mut Context<Self>,
    ) {
        if self.history_attempt != Some(attempt) || self.history_scope != scope {
            self.suggestions = None;
            self.selected_suggestion = None;
            self.dismissed_suggestions = None;
            self.suggestion_selection_invalidated = false;
        }
        self.command_history = Some(history);
        self.history_scope = scope;
        self.history_attempt = Some(attempt);
        self.history_vault_id = vault_id;
        cx.notify();
    }

    pub fn clear_vault_suggestions(&mut self, cx: &mut Context<Self>) {
        self.command_history = None;
        self.history_scope = None;
        self.suggestions = None;
        self.selected_suggestion = None;
        self.dismissed_suggestions = None;
        self.suggestion_selection_invalidated = false;
        cx.notify();
    }

    fn refresh_suggestions(&mut self) {
        let updated = (|| {
            if !self.command_suggestions
                || self.offline_engine.is_some()
                || self.ime_preedit.is_some()
                || self.broadcast_targets.as_ref().is_some_and(|targets| {
                    let targets = targets.read();
                    targets.len() >= 2 && targets.contains(&self.session_id)
                })
                || !self.registry.get(self.session_id).is_some_and(|handle| {
                    handle.metadata().state == pipit_core::SessionState::Running
                })
            {
                return None;
            }
            let session = self.session()?;
            let context = session.editable_input_context()?;
            if self.dismissed_suggestions.as_ref() == Some(&context) {
                return None;
            }
            let index = self.snippet_index.as_ref()?.read();
            let history = self
                .command_history
                .as_ref()
                .map(|history| history.read().clone())
                .flatten();
            let snapshot = query_suggestions(
                SuggestionQuery {
                    vault_id: self.history_vault_id,
                    scope: self.history_scope.as_ref(),
                    text: &context.text,
                    cursor: context.cursor,
                    limit: 8,
                },
                &index,
                history.as_ref(),
            );
            if snapshot.candidates.is_empty() {
                return None;
            }
            Some(DisplayedSuggestions {
                context,
                attempt: self.history_attempt?,
                runtime: session,
                snapshot,
            })
        })();
        let previous_selection = self.selected_suggestion.take();
        let same_input =
            self.suggestions
                .as_ref()
                .zip(updated.as_ref())
                .is_some_and(|(previous, next)| {
                    previous.context == next.context
                        && previous.attempt == next.attempt
                        && Arc::ptr_eq(&previous.runtime, &next.runtime)
                });
        if let Some(index) = previous_selection {
            if same_input {
                self.selected_suggestion = self
                    .suggestions
                    .as_ref()
                    .and_then(|previous| previous.snapshot.candidates.get(index))
                    .zip(updated.as_ref())
                    .and_then(|(selected, next)| {
                        next.snapshot.candidates.iter().position(|candidate| {
                            candidate.source == selected.source
                                && candidate.text == selected.text
                                && candidate.range == selected.range
                        })
                    });
                self.suggestion_selection_invalidated = self.selected_suggestion.is_none();
            } else {
                self.suggestion_selection_invalidated = updated.is_none();
            }
        }
        if !same_input {
            self.suggestion_scroll.set_offset(point(px(0.), px(0.)));
        }
        self.suggestions = updated;
    }

    fn route_suggestion_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(display) = self.suggestions.clone() else {
            return false;
        };
        let key = &event.keystroke;
        let plain = key.modifiers == gpui_kit::Modifiers::default();
        if plain && matches!(key.key.as_str(), "up" | "down") {
            let count = display.snapshot.candidates.len();
            let selected = self.selected_suggestion.map_or(
                if key.key == "up" { count - 1 } else { 0 },
                |current| {
                    if key.key == "up" {
                        (current + count - 1) % count
                    } else {
                        (current + 1) % count
                    }
                },
            );
            self.selected_suggestion = Some(selected);
            self.suggestion_selection_invalidated = false;
            self.suggestion_scroll.scroll_to_item(selected);
        } else if plain && key.key == "tab" && self.selected_suggestion.is_some() {
            if !self.apply_suggestion(self.selected_suggestion.unwrap(), &display, cx) {
                return false;
            }
        } else if plain
            && key.key == "right"
            && display
                .snapshot
                .ghost_suffix(&display.context.text)
                .is_some()
        {
            if !self.apply_suggestion(0, &display, cx) {
                return false;
            }
        } else if plain && key.key == "escape" {
            self.dismissed_suggestions = Some(display.context);
            self.suggestions = None;
            self.selected_suggestion = None;
            self.suggestion_selection_invalidated = false;
        } else {
            self.selected_suggestion = None;
            self.suggestion_selection_invalidated = false;
            return false;
        }
        cx.notify();
        cx.stop_propagation();
        window.prevent_default();
        true
    }

    fn apply_suggestion(
        &mut self,
        index: usize,
        expected: &DisplayedSuggestions,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(candidate) = expected.snapshot.candidates.get(index) else {
            return false;
        };
        let Some(session) = self.session() else {
            return false;
        };
        let Some(snippets) = &self.snippet_index else {
            return false;
        };
        if self.ime_preedit.is_some()
            || self.history_attempt != Some(expected.attempt)
            || !Arc::ptr_eq(&session, &expected.runtime)
            || self
                .registry
                .get(self.session_id)
                .is_none_or(|handle| handle.metadata().state != pipit_core::SessionState::Running)
            || session.editable_input_context().as_ref() != Some(&expected.context)
            || !snippets.read().is_enabled()
            || snippets.read().version() != expected.snapshot.snippet_version
            || self.broadcast_targets.as_ref().is_some_and(|targets| {
                let targets = targets.read();
                targets.len() >= 2 && targets.contains(&self.session_id)
            })
        {
            return false;
        }
        if candidate.source == SuggestionSource::History {
            let valid = self
                .command_history
                .as_ref()
                .and_then(|history| history.read().clone())
                .is_some_and(|history| {
                    history.is_current() && history.version() == expected.snapshot.history_version
                });
            if !valid {
                return false;
            }
        }
        let (replacement_text, cursor_left) =
            if let SuggestionSource::Snippet { id, revision, .. } = &candidate.source {
                let record = snippets.read().get_by_id(*id).cloned();
                let Some(record) = record.filter(|record| record.meta.revision == *revision) else {
                    return false;
                };
                let request = || SnippetExpansionRequest {
                    session_id: self.session_id,
                    context: expected.context.clone(),
                    range: candidate.range.clone(),
                    snippet_id: *id,
                    snippet_revision: *revision,
                    index_version: expected.snapshot.snippet_version,
                    connection_attempt: Some(expected.attempt),
                    runtime: Arc::downgrade(&session),
                };
                match pipit_core::terminal_expansion_plan(
                    &record,
                    session.engine().modes().bracketed_paste,
                ) {
                    pipit_core::TerminalExpansionPlan::Inline { text, cursor_left } => {
                        (text, cursor_left)
                    }
                    pipit_core::TerminalExpansionPlan::ConfirmLines => {
                        cx.emit(TerminalViewEvent::ConfirmSnippetLines(request()));
                        self.suggestions = None;
                        self.selected_suggestion = None;
                        self.suggestion_selection_invalidated = false;
                        cx.notify();
                        return true;
                    }
                    pipit_core::TerminalExpansionPlan::Popover => {
                        cx.emit(TerminalViewEvent::StageSnippet(request()));
                        self.suggestions = None;
                        self.selected_suggestion = None;
                        self.suggestion_selection_invalidated = false;
                        cx.notify();
                        return true;
                    }
                }
            } else {
                (candidate.text.expose().to_owned(), 0usize)
            };
        if let Err(error) = session.replace_shell_token_with_cursor_left(
            &expected.context,
            candidate.range.clone(),
            &replacement_text,
            cursor_left,
        ) {
            let chinese = self.language == ResolvedLanguage::ZhCn;
            let message = if replacement_text.contains(['\n', '\r', '\t'])
                && !session.engine().modes().bracketed_paste
            {
                if chinese {
                    "此 Shell 未启用多行粘贴，已保留原输入。"
                } else {
                    "This Shell has not enabled multiline paste. The input was preserved."
                }
                .to_owned()
            } else {
                error.to_string()
            };
            cx.emit(TerminalViewEvent::SuggestionFailed(message));
            return false;
        }
        if let SuggestionSource::Snippet { id, .. } = candidate.source {
            cx.emit(TerminalViewEvent::SnippetUsed {
                vault_id: self.history_vault_id,
                snippet_id: id,
            });
        }
        self.suggestions = None;
        self.selected_suggestion = None;
        self.suggestion_selection_invalidated = false;
        self.history.invalidate();
        cx.emit(TerminalViewEvent::UserActivity(self.session_id));
        cx.notify();
        true
    }

    fn render_suggestion_popup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let display = self.suggestions.as_ref()?;
        if display
            .snapshot
            .ghost_suffix(&display.context.text)
            .is_some()
            && self.selected_suggestion.is_none()
        {
            return None;
        }
        let metrics = self.layout_metrics;
        let width = f32::from(metrics.bounds.size.width);
        let height = f32::from(metrics.bounds.size.height);
        let row_height = 28.;
        let desired = (display.snapshot.candidates.len() as f32 * row_height + 8.).min(232.);
        let cursor_y =
            metrics.padding_px + metrics.cursor_row as f32 * f32::from(metrics.line_height);
        let line_height = f32::from(metrics.line_height);
        let (left, top, popup_width, popup_height) = suggestion_popup_bounds(
            width,
            height,
            metrics.padding_px
                + f32::from(metrics.gutter_width)
                + metrics.cursor_col as f32 * f32::from(metrics.cell_width),
            cursor_y,
            line_height,
            desired,
        )?;
        let expected = display.clone();
        let chinese = self.language == ResolvedLanguage::ZhCn;
        let theme_radius = cx.theme().radius;
        let row_radius = px((f32::from(theme_radius) - 2.0).max(0.0));
        let item_font_size = px((f32::from(cx.theme().font_size) - 1.0).max(11.0));
        let meta_font_size = px((f32::from(cx.theme().font_size) - 2.0).max(11.0));
        let mut popup = div()
            .id("terminal-command-suggestions")
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(popup_width))
            .max_h(px(popup_height))
            .min_w_0()
            .rounded(theme_radius)
            .border_1()
            .border_color(cx.theme().input)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .py(px(4.))
            .overflow_y_scroll()
            .track_scroll(&self.suggestion_scroll)
            .shadow_md()
            .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation()
            });
        for (index, candidate) in display.snapshot.candidates.iter().enumerate() {
            let selected = self.selected_suggestion == Some(index);
            let exact = candidate.exact;
            let (preview, lines) = suggestion_preview(candidate.text.expose());
            let (trigger, detail) = match &candidate.source {
                SuggestionSource::Snippet {
                    trigger, staged, ..
                } => (
                    Some(trigger.clone()),
                    if lines > 1 || pipit_core::is_multiline(candidate.text.expose()) {
                        Some(if chinese {
                            format!("{lines} 行")
                        } else {
                            format!("{lines} lines")
                        })
                    } else if *staged {
                        Some(if chinese { "参数" } else { "Parameters" }.to_owned())
                    } else {
                        None
                    },
                ),
                SuggestionSource::History => (
                    None,
                    Some(if chinese { "历史" } else { "History" }.to_owned()),
                ),
            };
            let expected = expected.clone();
            let row_fg = if selected {
                cx.theme().accent_foreground
            } else {
                cx.theme().popover_foreground
            };
            let row_muted = if selected {
                cx.theme().accent_foreground
            } else {
                cx.theme().muted_foreground
            };
            let list_hover = cx.theme().list_hover;
            popup = popup.child(
                div()
                    .id(SharedString::from(format!("terminal-suggestion-{index}")))
                    .aria_label(format!(
                        "{} {} {}",
                        trigger.as_deref().unwrap_or(""),
                        preview,
                        detail.as_deref().unwrap_or("")
                    ))
                    .h(px(row_height))
                    .mx(px(4.))
                    .px(px(6.))
                    .rounded(row_radius)
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .text_color(row_fg)
                    .bg(if selected {
                        cx.theme().accent
                    } else if exact {
                        cx.theme().list_even
                    } else {
                        cx.theme().popover
                    })
                    .when(!selected, |row| row.hover(move |s| s.bg(list_hover)))
                    .when_some(trigger, |row, trigger| {
                        row.child(
                            div()
                                .max_w(px(120.0))
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .truncate()
                                .font_family(self.font_family.clone())
                                .text_size(item_font_size)
                                .text_color(row_muted)
                                .child(trigger),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(self.font_family.clone())
                            .text_size(item_font_size)
                            .text_color(row_fg)
                            .child(preview),
                    )
                    .when_some(detail, |row, detail| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_size(meta_font_size)
                                .text_color(row_muted)
                                .child(detail),
                        )
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if view.focus_handle.is_focused(window) {
                            view.apply_suggestion(index, &expected, cx);
                        }
                        cx.stop_propagation();
                    }))
                    .test_support(),
            );
        }
        Some(
            gpui_kit::base::ScrollBounce::new(
                "terminal-command-suggestions-bounce",
                &self.suggestion_scroll,
                popup.restrict_scroll_to_axis().test_support(),
            )
            .into_any_element(),
        )
    }

    fn try_expand_snippet(
        &mut self,
        session: &Arc<TerminalSession>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self
            .registry
            .get(self.session_id)
            .is_some_and(|h| h.metadata().state == pipit_core::SessionState::Running)
        {
            return false;
        }
        if self.ime_preedit.is_some()
            || self.broadcast_targets.as_ref().is_some_and(|targets| {
                let targets = targets.read();
                targets.len() >= 2 && targets.contains(&self.session_id)
            })
        {
            return false;
        }
        let Some(index) = &self.snippet_index else {
            return false;
        };
        let Some(context) = session.editable_input_context() else {
            return false;
        };
        let matched = {
            let index = index.read();
            index
                .match_before_cursor(&context.text, context.cursor)
                .map(|(range, record)| (range, record.clone(), index.version()))
        };
        let Some((range, record, index_version)) = matched else {
            return false;
        };
        let plan =
            pipit_core::terminal_expansion_plan(&record, session.engine().modes().bracketed_paste);
        match plan {
            pipit_core::TerminalExpansionPlan::Inline { text, cursor_left } => {
                if session
                    .replace_shell_token_with_cursor_left(&context, range, &text, cursor_left)
                    .is_ok()
                {
                    self.history.invalidate();
                    cx.emit(TerminalViewEvent::UserActivity(self.session_id));
                    cx.emit(TerminalViewEvent::SnippetUsed {
                        vault_id: self.history_vault_id,
                        snippet_id: record.meta.id,
                    });
                    cx.notify();
                    true
                } else {
                    false
                }
            }
            pipit_core::TerminalExpansionPlan::ConfirmLines => {
                cx.emit(TerminalViewEvent::ConfirmSnippetLines(
                    SnippetExpansionRequest {
                        session_id: self.session_id,
                        context,
                        range,
                        snippet_id: record.meta.id,
                        snippet_revision: record.meta.revision,
                        index_version,
                        connection_attempt: self.history_attempt,
                        runtime: Arc::downgrade(session),
                    },
                ));
                true
            }
            pipit_core::TerminalExpansionPlan::Popover => {
                cx.emit(TerminalViewEvent::StageSnippet(SnippetExpansionRequest {
                    session_id: self.session_id,
                    context,
                    range,
                    snippet_id: record.meta.id,
                    snippet_revision: record.meta.revision,
                    index_version,
                    connection_attempt: self.history_attempt,
                    runtime: Arc::downgrade(session),
                }));
                true
            }
        }
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Do not focus/change IME or selection when manipulating terminal chrome.
        if self.scrollbar_at(event.position) {
            if event.button == gpui_kit::MouseButton::Left {
                let bar = self.layout_metrics.scrollbar.unwrap();
                let grab = if bar.thumb.contains(&event.position) {
                    f32::from(event.position.y - bar.thumb.top())
                } else {
                    f32::from(bar.thumb.size.height) / 2.0
                };
                self.scrollbar_drag = Some(grab);
                self.scrollbar_hovered = true;
                self.invalidate_hovered_link();
                self.scroll_to_pointer(event.position, grab);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        window.focus(&self.focus_handle, cx);
        if let Some(engine) = &self.offline_engine {
            if event.button == gpui_kit::MouseButton::Left {
                let (row, col) = self.layout_metrics.point_to_cell(event.position);
                let kind = match event.click_count {
                    2 => SelectionKind::Word,
                    3 => SelectionKind::Line,
                    _ => SelectionKind::Character,
                };
                engine.start_selection(row, col, kind);
                self.dragging_selection = true;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        let Some(session) = self.session() else {
            return;
        };
        let (row, col) = self.layout_metrics.point_to_cell(event.position);

        // Cmd+Click (macOS) / Ctrl+Click (Windows/Linux) activates a link.
        if self.cmd_click_urls
            && is_url_click_modifier(event.modifiers)
            && event.button == gpui_kit::MouseButton::Left
        {
            let snap = session.engine().snapshot(true);
            if let Some(link) = link_at(&snap, row, col) {
                match link.target {
                    LinkTarget::Web(url) => cx.open_url(&url),
                    target => cx.emit(TerminalViewEvent::ActionLinkRequested {
                        session_id: self.session_id,
                        position: event.position,
                        target,
                    }),
                }
                cx.stop_propagation();
                return;
            }
        }

        // Mouse reporting passthrough when requested by remote app (Shift overrides for local selection).
        let modes = session.engine().modes();
        if modes.mouse_reporting_active()
            && !event.modifiers.shift
            && let Some(btn) = gpui_to_term_mouse_button(event.button)
            && let Some(bytes) = encode_mouse(
                btn,
                MouseAction::Press,
                col,
                row,
                gpui_to_term_modifiers(event.modifiers),
                modes,
            )
        {
            let _ = session.write(&bytes);
            cx.stop_propagation();
            return;
        }

        if event.button == gpui_kit::MouseButton::Middle {
            match self.middle_click_action {
                MiddleClickAction::Paste => {
                    self.paste_clipboard(cx);
                    cx.stop_propagation();
                }
                MiddleClickAction::ContextMenu => {
                    cx.emit(TerminalViewEvent::ContextMenuRequested {
                        session_id: self.session_id,
                        position: event.position,
                        block_id: self
                            .show_command_blocks
                            .then(|| session.engine().command_block_at(row))
                            .flatten()
                            .map(|block| block.id),
                    });
                    cx.stop_propagation();
                }
                MiddleClickAction::None => {}
            }
            return;
        }

        if event.button == gpui_kit::MouseButton::Right {
            match self.right_click_action {
                RightClickAction::Paste => {
                    self.paste_clipboard(cx);
                    cx.stop_propagation();
                }
                RightClickAction::ContextMenu => {
                    cx.emit(TerminalViewEvent::ContextMenuRequested {
                        session_id: self.session_id,
                        position: event.position,
                        block_id: self
                            .show_command_blocks
                            .then(|| session.engine().command_block_at(row))
                            .flatten()
                            .map(|block| block.id),
                    });
                    cx.stop_propagation();
                }
            }
            return;
        }

        if event.button == gpui_kit::MouseButton::Left {
            let kind = match event.click_count {
                2 => SelectionKind::Word,
                3 => SelectionKind::Line,
                _ => {
                    if event.modifiers.alt {
                        SelectionKind::Block
                    } else {
                        SelectionKind::Character
                    }
                }
            };
            session.engine().start_selection(row, col, kind);
            self.dragging_selection = true;
            cx.notify();
        }
    }

    fn handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.handle_scrollbar_drag(event, cx) {
            return;
        }
        let over_scrollbar = self.scrollbar_at(event.position);
        if self.scrollbar_hovered != over_scrollbar {
            self.scrollbar_hovered = over_scrollbar;
            cx.notify();
        }
        if over_scrollbar && !self.dragging_selection {
            if self.invalidate_hovered_link() {
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if let Some(engine) = &self.offline_engine {
            if self.dragging_selection && event.pressed_button == Some(gpui_kit::MouseButton::Left)
            {
                let (row, col) = self.layout_metrics.point_to_cell(event.position);
                engine.update_selection(row, col);
                cx.notify();
            }
            return;
        }
        let Some(session) = self.session() else {
            return;
        };
        let (row, col) = self.layout_metrics.point_to_cell(event.position);

        // Cmd+Hover (macOS) / Ctrl+Hover (Windows/Linux) URL detection
        if self.cmd_click_urls && is_url_click_modifier(event.modifiers) {
            if self.last_hover_cell != Some((row, col)) {
                self.last_hover_cell = Some((row, col));
                let snap = session.engine().snapshot(true);
                let next_link = link_at(&snap, row, col);
                if next_link != self.hovered_link {
                    self.hovered_link = next_link;
                    cx.notify();
                }
            }
        } else {
            if self.invalidate_hovered_link() {
                cx.notify();
            }
        }

        let modes = session.engine().modes();
        if modes.mouse_reporting_active() && !event.modifiers.shift {
            let btn = event
                .pressed_button
                .and_then(gpui_to_term_mouse_button)
                .unwrap_or(TermMouseButton::None);
            if let Some(bytes) = encode_mouse(
                btn,
                MouseAction::Motion,
                col,
                row,
                gpui_to_term_modifiers(event.modifiers),
                modes,
            ) {
                let _ = session.write(&bytes);
            }
            return;
        }

        if self.dragging_selection && event.pressed_button == Some(gpui_kit::MouseButton::Left) {
            session.engine().update_selection(row, col);
            cx.notify();
        }
    }

    fn handle_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.finish_scrollbar_drag(event, cx) {
            return;
        }
        let was_dragging = self.dragging_selection;
        self.dragging_selection = false;
        if !was_dragging && self.scrollbar_at(event.position) {
            cx.stop_propagation();
            return;
        }
        if self.offline_engine.is_some() {
            if was_dragging && event.button == gpui_kit::MouseButton::Left && self.copy_on_select {
                let _ = self.copy_selection(cx);
            }
            return;
        }
        let Some(session) = self.session() else {
            return;
        };
        let modes = session.engine().modes();
        if modes.mouse_reporting_active() && !event.modifiers.shift {
            let (row, col) = self.layout_metrics.point_to_cell(event.position);
            if let Some(btn) = gpui_to_term_mouse_button(event.button)
                && let Some(bytes) = encode_mouse(
                    btn,
                    MouseAction::Release,
                    col,
                    row,
                    gpui_to_term_modifiers(event.modifiers),
                    modes,
                )
            {
                let _ = session.write(&bytes);
                cx.stop_propagation();
            }
            return;
        }

        if was_dragging && event.button == gpui_kit::MouseButton::Left && self.copy_on_select {
            let _ = self.copy_selection(cx);
        }
    }

    fn handle_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = cx.background_executor().now();
        if let Some(engine) = &self.offline_engine {
            let line_h = f32::from(self.layout_metrics.line_height).max(16.0);
            let delta =
                self.scroll_accumulator
                    .consume(event.delta, event.touch_phase, line_h, now);
            if delta != 0 {
                engine.scroll_display(delta);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        cx.emit(TerminalViewEvent::UserActivity(self.session_id));
        let Some(session) = self.session() else {
            return;
        };

        let line_h = f32::from(self.layout_metrics.line_height).max(16.0);
        let delta_lines =
            self.scroll_accumulator
                .consume(event.delta, event.touch_phase, line_h, now);
        if delta_lines == 0 {
            cx.stop_propagation();
            return;
        }

        let modes = session.engine().modes();
        if modes.mouse_reporting_active()
            && !event.modifiers.shift
            && !self.scrollbar_at(event.position)
        {
            let (row, col) = self.layout_metrics.point_to_cell(event.position);
            let btn = if delta_lines > 0 {
                TermMouseButton::WheelUp
            } else {
                TermMouseButton::WheelDown
            };
            for _ in 0..delta_lines.unsigned_abs().min(5) {
                if let Some(bytes) = encode_mouse(
                    btn,
                    MouseAction::Press,
                    col,
                    row,
                    gpui_to_term_modifiers(event.modifiers),
                    modes,
                ) {
                    let _ = session.write(&bytes);
                }
            }
        } else {
            session.engine().scroll_display(delta_lines);
            self.invalidate_hovered_link();
            cx.notify();
        }
        cx.stop_propagation();
    }
}

/// Preserves sub-line scroll fractions from trackpads and slow macOS mouse wheels instead of
/// discarding every packet smaller than half a terminal row.
#[derive(Default)]
struct ScrollAccumulator {
    remainder: f32,
    last_event_at: Option<Instant>,
    last_line_wheel_at: Option<Instant>,
}

impl ScrollAccumulator {
    fn consume(
        &mut self,
        delta: ScrollDelta,
        touch_phase: gpui_kit::TouchPhase,
        line_height: f32,
        now: Instant,
    ) -> i32 {
        let delta_lines = match delta {
            ScrollDelta::Lines(pt) => {
                let gap = self
                    .last_line_wheel_at
                    .replace(now)
                    .map(|prev| now.saturating_duration_since(prev));
                normalize_line_wheel(pt.y, gap, cfg!(target_os = "macos"))
            }
            ScrollDelta::Pixels(pt) => f32::from(pt.y) / line_height.max(1.0),
        };
        if !delta_lines.is_finite() || delta_lines == 0.0 {
            if matches!(
                touch_phase,
                gpui_kit::TouchPhase::Started
                    | gpui_kit::TouchPhase::Ended
                    | gpui_kit::TouchPhase::Cancelled
            ) {
                self.remainder = 0.0;
            }
            return 0;
        }
        let idle_reset = self
            .last_event_at
            .replace(now)
            .is_some_and(|prev| now.saturating_duration_since(prev) > Duration::from_millis(250));
        if idle_reset
            || touch_phase == gpui_kit::TouchPhase::Started
            || (self.remainder != 0.0 && self.remainder.signum() != delta_lines.signum())
        {
            self.remainder = 0.0;
        }
        self.remainder += delta_lines;
        let whole = self.remainder.trunc() as i32;
        self.remainder -= whole as f32;
        whole
    }
}

fn normalize_line_wheel(lines_y: f32, gap: Option<Duration>, is_macos: bool) -> f32 {
    if !lines_y.is_finite() || lines_y.abs() < 1e-4 {
        return 0.0;
    }
    if is_macos {
        let discrete_gap = gap.is_none_or(|elapsed| elapsed >= Duration::from_millis(25));
        let mag = lines_y.abs();
        let scaled = mag * 1.5;
        let boosted = if discrete_gap && mag < 1.0 {
            scaled.max(1.0)
        } else {
            scaled
        };
        lines_y.signum() * boosted
    } else {
        lines_y
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        self.ime_preedit.clone()
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let len = self
            .ime_preedit
            .as_ref()
            .map(|s| s.encode_utf16().count())
            .unwrap_or(0);
        Some(UTF16Selection {
            range: len..len,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.ime_preedit
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(|s| 0..s.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.ime_preedit.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.offline_engine.is_some() {
            return;
        }
        cx.emit(TerminalViewEvent::UserActivity(self.session_id));
        self.ime_preedit = None;
        self.selected_suggestion = None;
        self.suggestion_selection_invalidated = false;
        if !text.is_empty() {
            if let Some(session) = self.session()
                && let Some(shell) = self.history_shell(&session)
            {
                let screen = session.engine().snapshot(true);
                self.history.refresh(&screen);
                self.history.text(text, &screen, shell);
            } else {
                self.history.reset_line();
            }
            dispatch_broadcast_bytes(
                self.session_id,
                text.as_bytes(),
                &self.registry,
                self.broadcast_targets.as_ref(),
            );
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.offline_engine.is_some() {
            return;
        }
        cx.emit(TerminalViewEvent::UserActivity(self.session_id));
        if new_text.is_empty() {
            self.ime_preedit = None;
        } else {
            self.ime_preedit = Some(new_text.to_string());
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let offset = self
            .ime_preedit
            .as_deref()
            .map_or(0, |text| preedit_column_for_utf16(text, range_utf16.start));
        let column = (self.layout_metrics.cursor_col + offset)
            .min(self.layout_metrics.cols.saturating_sub(1));
        Some(
            self.layout_metrics
                .cell_bounds(self.layout_metrics.cursor_row, column),
        )
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let text = self.ime_preedit.as_deref().unwrap_or("");
        let (row, column) = self.layout_metrics.point_to_cell(point);
        if row < self.layout_metrics.cursor_row {
            return Some(0);
        }
        if row > self.layout_metrics.cursor_row {
            return Some(text.encode_utf16().count());
        }
        Some(preedit_utf16_for_column(
            text,
            column.saturating_sub(self.layout_metrics.cursor_col),
        ))
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        if focused && !self.cursor_blink_focused {
            self.cursor_blink_visible = true;
        }
        self.cursor_blink_focused = focused;
        if focused {
            self.refresh_suggestions();
        } else {
            self.suggestions = None;
            self.selected_suggestion = None;
            self.suggestion_selection_invalidated = false;
        }
        let suggestion_popup = self.render_suggestion_popup(cx);
        let session = self.session();
        let protection = session
            .as_ref()
            .is_some_and(|session| session.output_protection_active());
        let paused = session
            .as_ref()
            .is_some_and(|session| session.scroll_paused());
        let can_pause = session
            .as_ref()
            .is_some_and(|session| !session.engine().modes().alt_screen);
        let chinese = self.language == ResolvedLanguage::ZhCn;
        let warning = cx.theme().warning;
        let ring = cx.theme().ring;
        let theme_radius = cx.theme().radius;
        let theme_input = cx.theme().input;
        let popover = cx.theme().popover;
        let popover_fg = cx.theme().popover_foreground;
        let ui_caption = px((f32::from(cx.theme().font_size) - 1.0).max(11.0));
        let warning_surface = popover.blend(warning.opacity(0.14));
        let cursor_style = if self.scrollbar_active() {
            CursorStyle::Arrow
        } else if self.hovered_link.is_some() {
            CursorStyle::PointingHand
        } else {
            CursorStyle::IBeam
        };
        let action_hint = self.hovered_link.as_ref().map(|link| match link.target {
            LinkTarget::Web(_) => {
                if chinese {
                    "点击打开网页"
                } else {
                    "Click to open"
                }
            }
            _ => {
                if chinese {
                    "点击查看链接操作"
                } else {
                    "Click for link actions"
                }
            }
        });

        let offline_width = self
            .offline_engine
            .as_ref()
            .map(|engine| engine.size().cols)
            .map(|cols| {
                let family = self.font_family.clone();
                let font_size = px(self.font_size());
                let grid = self.font_grid(&family, font_size, window, cx);
                let scale = window.scale_factor().max(1.0);
                let cell_width = (grid.raw_cell_width * scale).round() / scale;
                px(f32::from(cols) * cell_width
                    + 2.0 * self.terminal_padding_px
                    + SCROLLBAR_LANE_PX)
            });

        div()
            .relative()
            .size_full()
            .when_some(offline_width, |element, width| element.min_w(width))
            .cursor(cursor_style)
            .when(!self.typography_preview, |element| {
                element
                    .track_focus(&self.focus_handle)
                    .on_key_down(cx.listener(Self::handle_key_down))
                    .on_mouse_down(
                        gpui_kit::MouseButton::Left,
                        cx.listener(Self::handle_mouse_down),
                    )
                    .on_mouse_down(
                        gpui_kit::MouseButton::Middle,
                        cx.listener(Self::handle_mouse_down),
                    )
                    .on_mouse_down(
                        gpui_kit::MouseButton::Right,
                        cx.listener(Self::handle_mouse_down),
                    )
                    .on_mouse_move(cx.listener(Self::handle_mouse_move))
                    .on_mouse_exit(cx.listener(|view, _: &MouseExitEvent, _, cx| {
                        let scrollbar_changed = view.scrollbar_hovered;
                        view.scrollbar_hovered = false;
                        let hover_changed = view.invalidate_hovered_link();
                        if scrollbar_changed || hover_changed {
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        gpui_kit::MouseButton::Left,
                        cx.listener(Self::handle_mouse_up),
                    )
                    .on_mouse_up(
                        gpui_kit::MouseButton::Middle,
                        cx.listener(Self::handle_mouse_up),
                    )
                    .on_mouse_up(
                        gpui_kit::MouseButton::Right,
                        cx.listener(Self::handle_mouse_up),
                    )
                    .on_scroll(cx.listener(Self::handle_scroll_wheel))
            })
            .child(TerminalElement::new(
                cx.entity(),
                session,
                self.offline_engine.clone(),
                Arc::clone(&self.registry),
                self.focus_handle.clone(),
                self.font_family.clone(),
                px(self.font_size()),
                self.line_height_multiplier,
                self.terminal_padding_px,
                self.font_ligatures,
                self.cursor_blink_visible,
                self.ime_preedit.clone(),
                self.hovered_link.clone(),
                self.timestamps,
                self.zebra_stripes,
                self.background_alpha,
                self.defer_resize,
            ))
            .when_some(suggestion_popup, |element, popup| element.child(popup))
            .when(self.bell_flash, |element| {
                element.child(
                    div()
                        .absolute()
                        .inset_0()
                        .border_1()
                        .border_color(ring.opacity(0.75))
                        .bg(ring.opacity(0.06)),
                )
            })
            .when_some(action_hint, |element, hint| {
                element.child(
                    div()
                        .absolute()
                        .bottom(px(8.0))
                        .left(px(8.0))
                        .rounded(theme_radius)
                        .border_1()
                        .border_color(theme_input)
                        .shadow_md()
                        .px(px(8.0))
                        .py(px(3.0))
                        .bg(popover)
                        .text_color(popover_fg)
                        .text_size(ui_caption)
                        .whitespace_nowrap()
                        .child(hint),
                )
            })
            .when(protection, |element| {
                element.child(
                    h_flex()
                        .id("terminal-output-protection")
                        .absolute()
                        .bottom(px(8.0))
                        .left(px(8.0))
                        .right(px(8.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .gap(px(8.0))
                        .items_center()
                        .rounded(theme_radius)
                        .bg(warning_surface)
                        .border_1()
                        .border_color(warning.opacity(0.6))
                        .shadow_sm()
                        .text_color(popover_fg)
                        .text_size(ui_caption)
                        .occlude()
                        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                        .on_mouse_up(gpui_kit::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation()
                        })
                        .on_mouse_up(gpui_kit::MouseButton::Right, |_, _, cx| {
                            cx.stop_propagation()
                        })
                        .on_mouse_move(|_, _, cx| cx.stop_propagation())
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .xsmall()
                                .text_color(warning),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(if chinese {
                            "高频输出保护"
                        } else {
                            "High-rate output protection"
                        }))
                        .when(can_pause, |element| {
                            element.child(
                                Button::new("terminal-output-pause")
                                    .outline()
                                    .xsmall()
                                    .label(if paused {
                                        if chinese {
                                            "恢复滚动"
                                        } else {
                                            "Resume scroll"
                                        }
                                    } else if chinese {
                                        "暂停滚动"
                                    } else {
                                        "Pause scroll"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let Some(session) = this.session() {
                                            session.set_scroll_paused(!session.scroll_paused());
                                        }
                                        window.focus(&this.focus_handle, cx);
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(
                            Button::new("terminal-output-interrupt")
                                .danger()
                                .xsmall()
                                .label(if chinese {
                                    "中断"
                                } else {
                                    "Interrupt Ctrl+C"
                                })
                                .tooltip(if chinese {
                                    "中断输出（Ctrl+C）"
                                } else {
                                    "Interrupt output (Ctrl+C)"
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(session) = this.session() {
                                        let _ = session.interrupt_output();
                                    }
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                })),
                        ),
                )
            })
    }
}

fn is_url_click_modifier(mods: gpui_kit::Modifiers) -> bool {
    #[cfg(target_os = "macos")]
    {
        mods.platform
    }
    #[cfg(not(target_os = "macos"))]
    {
        mods.control && !mods.alt && !mods.platform
    }
}

fn gpui_to_term_modifiers(mods: gpui_kit::Modifiers) -> TermModifiers {
    TermModifiers {
        ctrl: mods.control,
        alt: mods.alt,
        shift: mods.shift,
        super_key: mods.platform,
        left_alt: mods.alt,
    }
}

fn gpui_to_term_mouse_button(button: gpui_kit::MouseButton) -> Option<TermMouseButton> {
    match button {
        gpui_kit::MouseButton::Left => Some(TermMouseButton::Left),
        gpui_kit::MouseButton::Middle => Some(TermMouseButton::Middle),
        gpui_kit::MouseButton::Right => Some(TermMouseButton::Right),
        _ => None,
    }
}

fn gpui_key_to_term_key(ks: &Keystroke, force_char: bool) -> Option<KeyCode> {
    match ks.key.as_str() {
        "enter" => Some(KeyCode::Enter),
        "tab" => Some(KeyCode::Tab),
        "backspace" => Some(KeyCode::Backspace),
        "escape" => Some(KeyCode::Escape),
        "up" => Some(KeyCode::Up),
        "down" => Some(KeyCode::Down),
        "left" => Some(KeyCode::Left),
        "right" => Some(KeyCode::Right),
        "home" => Some(KeyCode::Home),
        "end" => Some(KeyCode::End),
        "pageup" => Some(KeyCode::PageUp),
        "pagedown" => Some(KeyCode::PageDown),
        "insert" => Some(KeyCode::Insert),
        "delete" => Some(KeyCode::Delete),
        "f1" => Some(KeyCode::F(1)),
        "f2" => Some(KeyCode::F(2)),
        "f3" => Some(KeyCode::F(3)),
        "f4" => Some(KeyCode::F(4)),
        "f5" => Some(KeyCode::F(5)),
        "f6" => Some(KeyCode::F(6)),
        "f7" => Some(KeyCode::F(7)),
        "f8" => Some(KeyCode::F(8)),
        "f9" => Some(KeyCode::F(9)),
        "f10" => Some(KeyCode::F(10)),
        "f11" => Some(KeyCode::F(11)),
        "f12" => Some(KeyCode::F(12)),
        other => {
            if force_char {
                let mut chars = other.chars();
                if let (Some(ch), None) = (chars.next(), chars.next()) {
                    return Some(KeyCode::Char(ch));
                }
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    struct SuggestionTransport {
        writes: parking_lot::Mutex<Vec<Vec<u8>>>,
    }
    impl pipit_core::TerminalTransport for SuggestionTransport {
        fn write(&self, data: &[u8]) -> pipit_core::CoreResult<()> {
            self.writes.lock().push(data.to_vec());
            Ok(())
        }
        fn resize(&self, _: pipit_core::TerminalSize) -> pipit_core::CoreResult<()> {
            Ok(())
        }
        fn take_output_rx(
            &self,
        ) -> Option<tokio::sync::mpsc::Receiver<pipit_core::TransportOutput>> {
            None
        }
        fn close(&self) -> pipit_core::CoreResult<()> {
            Ok(())
        }
        fn protocol_label(&self) -> &'static str {
            "SSH"
        }
    }

    #[gpui_kit::test]
    fn scrollbar_click_drag_and_release_isolate_terminal_input(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt;
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        for offline in [false, true] {
            let registry = Arc::new(SessionRegistry::new());
            let session_id = SessionId::new();
            let transport = Arc::new(SuggestionTransport {
                writes: parking_lot::Mutex::new(Vec::new()),
            });
            let session = TerminalSession::spawn(
                session_id,
                transport.clone(),
                pipit_core::TerminalSize::new(40, 10),
                1000,
                pipit_core::TerminalPalette::default(),
                registry.clone(),
                runtime.handle(),
            );
            registry
                .register_terminal(
                    pipit_core::SessionMetadata::new_terminal(session_id, "scrollbar", "SSH"),
                    transport.clone(),
                    Some(session.clone()),
                )
                .unwrap();
            let engine = if offline {
                Arc::new(pipit_terminal::TerminalEngine::new_offline(
                    pipit_core::TerminalSize::new(40, 10),
                    1000,
                    pipit_core::TerminalPalette::default(),
                ))
            } else {
                session.engine().clone()
            };
            for _ in 0..150 {
                engine.feed_bytes(b"history row\r\n");
            }
            // Even on the primary screen a remote app may request mouse reporting.
            engine.feed_bytes(b"\x1b[?1003h\x1b[?1006h");
            let settings = AppSettings::default();
            let (handle, view) = cx
                .update(|cx| {
                    gpui_kit::open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                                None,
                                size(px(500.0), px(240.0)),
                                cx,
                            ))),
                            ..Default::default()
                        },
                        cx,
                        |_, cx| {
                            cx.new(|cx| {
                                if offline {
                                    TerminalView::new_offline(engine.clone(), &settings, cx)
                                } else {
                                    TerminalView::new(session_id, registry, &settings, cx)
                                }
                            })
                        },
                    )
                })
                .unwrap();
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let metrics = view.read(cx).layout_metrics;
                let bar = metrics.scrollbar.expect("history exposes a scrollbar");
                assert!(
                    metrics.grid_origin().x
                        + metrics.cell_width * engine.snapshot(false).cols as f32
                        <= bar.track.left()
                );
                let position = point(bar.thumb.left() + px(1.0), bar.track.top() + px(1.0));
                view.update(cx, |view, _| {
                    view.ime_preedit = Some("输入".into());
                });
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        ..Default::default()
                    }),
                    cx,
                );
                assert!(view.read(cx).scrollbar_hovered);
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position,
                        button: gpui_kit::MouseButton::Left,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
                assert!(view.read(cx).scrollbar_drag.is_some());
                assert!(!view.read(cx).dragging_selection);
                assert!(engine.snapshot(false).display_offset > 0);
                assert_eq!(view.read(cx).ime_preedit.as_deref(), Some("输入"));
                // Capture keeps dragging beyond the pane; release cannot leak a mouse report.
                let outside = point(
                    bar.track.right() + px(100.0),
                    bar.track.bottom() + px(100.0),
                );
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: outside,
                        pressed_button: Some(gpui_kit::MouseButton::Left),
                        ..Default::default()
                    }),
                    cx,
                );
                assert_eq!(engine.snapshot(false).display_offset, 0);
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position: outside,
                        button: gpui_kit::MouseButton::Left,
                        ..Default::default()
                    }),
                    cx,
                );
                assert!(view.read(cx).scrollbar_drag.is_none());
                assert!(transport.writes.lock().is_empty());
                // Grabbing the actual thumb must not jump or clear a selection.
                engine.start_selection(0, 0, SelectionKind::Character);
                engine.update_selection(0, 5);
                let selected = engine.selected_text();
                assert!(selected.is_some());
                window.render_frame(cx);
                let thumb = view.read(cx).layout_metrics.scrollbar.unwrap().thumb;
                let grab = point(thumb.left() + px(1.0), thumb.top() + px(3.0));
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        position: grab,
                        button: gpui_kit::MouseButton::Left,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
                assert_eq!(engine.snapshot(false).display_offset, 0);
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(grab.x, bar.track.top() - px(100.0)),
                        pressed_button: Some(gpui_kit::MouseButton::Left),
                        ..Default::default()
                    }),
                    cx,
                );
                let snapshot = engine.snapshot(false);
                assert_eq!(snapshot.display_offset, snapshot.history_size);
                assert_eq!(engine.selected_text(), selected);
                // Screen switches during capture must still consume its release.
                engine.feed_bytes(b"\x1b[?1049h");
                window.render_frame(cx);
                assert!(view.read(cx).layout_metrics.scrollbar.is_none());
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        position: metrics.grid_origin(),
                        button: gpui_kit::MouseButton::Left,
                        ..Default::default()
                    }),
                    cx,
                );
                assert!(view.read(cx).scrollbar_drag.is_none());
                assert!(transport.writes.lock().is_empty());
                engine.feed_bytes(b"\x1b[?1049l");
                window.render_frame(cx);
                // Grid input remains a remote mouse event, not scrollbar interaction.
                if !offline {
                    window.dispatch_event(
                        PlatformInput::MouseDown(MouseDownEvent {
                            position: metrics.grid_origin() + point(px(1.0), px(1.0)),
                            button: gpui_kit::MouseButton::Left,
                            click_count: 1,
                            ..Default::default()
                        }),
                        cx,
                    );
                    assert!(!transport.writes.lock().is_empty());
                }
                engine.feed_bytes(b"\x1b[?1049h");
                window.render_frame(cx);
                assert!(view.read(cx).layout_metrics.scrollbar.is_none());
                engine.feed_bytes(b"\x1b[?1049l\x1b[3J");
                window.render_frame(cx);
                assert!(view.read(cx).layout_metrics.scrollbar.is_none());
                window.remove_window();
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn candidates_preserve_shell_keys_and_fill_only_after_explicit_selection(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt;
        use pipit_core::command_history::{CommandEvent, CommandHistoryData, SubmissionId};
        use std::sync::atomic::AtomicU64;
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let session_id = SessionId::new();
        let transport = Arc::new(SuggestionTransport {
            writes: parking_lot::Mutex::new(Vec::new()),
        });
        let session = TerminalSession::spawn(
            session_id,
            transport.clone(),
            pipit_core::TerminalSize::default(),
            100,
            pipit_core::TerminalPalette::default(),
            registry.clone(),
            runtime.handle(),
        );
        registry
            .register_terminal(
                pipit_core::SessionMetadata::new_terminal(session_id, "fixture", "SSH"),
                transport.clone(),
                Some(session.clone()),
            )
            .unwrap();
        let vault_id = uuid::Uuid::new_v4();
        let attempt = ConnectionAttempt {
            id: uuid::Uuid::new_v4(),
            generation: 1,
        };
        let scope = HistoryScope::ssh(
            vault_id,
            Some(uuid::Uuid::new_v4()),
            "fixture.invalid",
            22,
            "test",
        )
        .unwrap();
        let mut snippet = pipit_core::SnippetRecord::new("logs", "docker compose logs --f");
        snippet.trigger = Some("doc".into());
        let snippet_epoch = Arc::new(AtomicU64::new(1));
        let history_epoch = Arc::new(AtomicU64::new(1));
        let snippets = Arc::new(RwLock::new(
            pipit_core::SnippetTriggerIndex::build(1, [&snippet])
                .with_read_epoch(snippet_epoch.clone()),
        ));
        let mut data = CommandHistoryData::default();
        data.append(CommandEvent {
            id: SubmissionId {
                attempt_id: attempt.id,
                prompt_generation: 1,
                sequence: 1,
            },
            scope: scope.clone(),
            command: pipit_core::SecretText::new("docker compose logs --f nginx"),
            submitted_ms: 1,
            exit_code: None,
            recording: None,
            session_summary: None,
        });
        let history = Arc::new(RwLock::new(Some(HistorySnapshot::new(
            data,
            history_epoch.clone(),
            snippet_epoch,
        ))));
        let changed_snippets = snippets.clone();
        let settings = AppSettings::default();
        let (window_handle, view) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(500.), px(240.)),
                        cx,
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let view = cx.new(|cx| TerminalView::new(session_id, registry, &settings, cx));
                    view.update(cx, |view, cx| {
                        view.set_snippet_index(snippets, cx);
                        view.set_command_history(history, Some(scope), attempt, vault_id, cx);
                        window.focus(&view.focus_handle, cx);
                    });
                    view
                },
            )
            .unwrap()
        });
        let usage = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = usage.clone();
        let _usage_subscription = cx.update(|cx| {
            view.update(cx, |_, cx| {
                let entity = cx.entity();
                cx.subscribe(&entity, move |_, _, event: &TerminalViewEvent, _| {
                    if matches!(event, TerminalViewEvent::SnippetUsed { .. }) {
                        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                })
            })
        });
        session
            .engine()
            .feed_bytes(b"\x1b]133;A\x07host$ \x1b]133;B\x07");
        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("do", cx);
        })
        .unwrap();
        session.engine().feed_bytes(b"do");
        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("tab", cx);
        })
        .unwrap();
        assert_eq!(transport.writes.lock().last().unwrap(), b"\t");
        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("terminal-command-suggestions").is_none());
        })
        .unwrap();
        // Native completion redraws the same input line; both candidate sources return.
        session.engine().feed_bytes(b"c");
        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            assert!(window.find("terminal-command-suggestions").visible());
            let suggestions = view.read(cx).suggestions.as_ref().unwrap();
            assert_eq!(suggestions.snapshot.candidates.len(), 2);
            window.press("down", cx);
            window.press("down", cx);
            window.press("enter", cx);
        })
        .unwrap();
        let bytes = transport.writes.lock().last().unwrap().clone();
        assert_eq!(&bytes[..3], b"\x7f\x7f\x7f");
        assert!(bytes.ends_with(b"docker compose logs --f nginx"));
        assert!(!bytes.contains(&b'\r') && !bytes.contains(&b'\n'));
        assert_eq!(
            usage.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "showing and choosing history do not count a snippet use"
        );
        for (key, bytes) in [("up", b"\x1b[A"), ("down", b"\x1b[B")] {
            session
                .engine()
                .feed_bytes(b"\r\n\x1b]133;A\x07host$ \x1b]133;B\x07");
            cx.update_window(window_handle, |_, window, cx| {
                window.render_frame(cx);
                window.input("zz", cx);
            })
            .unwrap();
            session.engine().feed_bytes(b"zz");
            cx.update_window(window_handle, |_, window, cx| {
                window.render_frame(cx);
                window.press(key, cx);
                window.render_frame(cx);
                assert!(window.try_find("terminal-command-suggestions").is_none());
            })
            .unwrap();
            assert_eq!(transport.writes.lock().last().unwrap(), bytes);
            session.engine().feed_bytes(b"\r\x1b[6C\x1b[Kdo");
            cx.update_window(window_handle, |_, window, cx| {
                window.render_frame(cx);
                window.render_frame(cx);
                assert!(window.find("terminal-command-suggestions").visible());
                let suggestions = view.read(cx).suggestions.as_ref().unwrap();
                assert_eq!(suggestions.snapshot.candidates.len(), 2);
            })
            .unwrap();
        }
        session
            .engine()
            .feed_bytes(b"\r\n\x1b]133;A\x07host$ \x1b]133;B\x07");
        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("doc", cx);
        })
        .unwrap();
        session.engine().feed_bytes(b"doc");
        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("ctrl-shift-space", cx);
            window.press("down", cx);
        })
        .unwrap();
        history_epoch.store(3, std::sync::atomic::Ordering::Release);
        cx.update_window(window_handle, |_, window, cx| {
            window.press("tab", cx);
        })
        .unwrap();
        // A stale history selection cannot be applied; ordinary exact Tab may still expand its snippet.
        assert!(!transport.writes.lock().last().unwrap().ends_with(b"nginx"));
        assert_eq!(
            usage.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a completed exact expansion counts once"
        );
        session
            .engine()
            .feed_bytes(b"\r\n\x1b]133;A\x07host$ \x1b]133;B\x07");
        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("doc", cx);
        })
        .unwrap();
        session.engine().feed_bytes(b"doc");
        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("ctrl-shift-space", cx);
        })
        .unwrap();
        *changed_snippets.write() = pipit_core::SnippetTriggerIndex::build(
            3,
            std::iter::empty::<&pipit_core::SnippetRecord>(),
        );
        cx.update_window(window_handle, |_, window, cx| {
            window.press("tab", cx);
        })
        .unwrap();
        assert_eq!(transport.writes.lock().last().unwrap(), b"\t");
        assert_eq!(
            usage.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a deleted selected snippet cannot be filled or counted"
        );
        // A selected item that is deleted before Enter is canceled without
        // falling through to executing the abbreviation in the Shell.
        *changed_snippets.write() = pipit_core::SnippetTriggerIndex::build(5, [&snippet]);
        session
            .engine()
            .feed_bytes(b"\r\n\x1b]133;A\x07host$ \x1b]133;B\x07");
        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("doc", cx);
        })
        .unwrap();
        session.engine().feed_bytes(b"doc");
        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("down", cx);
        })
        .unwrap();
        *changed_snippets.write() = pipit_core::SnippetTriggerIndex::build(
            7,
            std::iter::empty::<&pipit_core::SnippetRecord>(),
        );
        let before = transport.writes.lock().len();
        cx.update_window(window_handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert_eq!(transport.writes.lock().len(), before);
        assert_eq!(usage.load(std::sync::atomic::Ordering::SeqCst), 1);
        cx.update_window(window_handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.replace_and_mark_text_in_range(None, "拼", None, window, cx)
            });
            let before = transport.writes.lock().len();
            window.press("down", cx);
            window.press("tab", cx);
            assert_eq!(transport.writes.lock().len(), before);
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn popup_reopens_scrolls_and_multiline_enter_fills_the_terminal(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt;
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let id = SessionId::new();
        let transport = Arc::new(SuggestionTransport {
            writes: parking_lot::Mutex::new(Vec::new()),
        });
        let session = TerminalSession::spawn(
            id,
            transport.clone(),
            pipit_core::TerminalSize::default(),
            100,
            Default::default(),
            registry.clone(),
            runtime.handle(),
        );
        registry
            .register_terminal(
                pipit_core::SessionMetadata::new_terminal(id, "fixture", "SSH"),
                transport.clone(),
                Some(session.clone()),
            )
            .unwrap();
        let mut records = Vec::new();
        for n in 0..8 {
            let mut record =
                pipit_core::SnippetRecord::new(format!("item {n}"), format!("echo item {n}"));
            record.trigger = Some(format!("item{n}"));
            records.push(record);
        }
        let mut multiline =
            pipit_core::SnippetRecord::new("System info", "echo first\necho second\necho third");
        multiline.trigger = Some("sysinfo".into());
        let multi_id = multiline.meta.id;
        records.push(multiline);
        let index = Arc::new(RwLock::new(pipit_core::SnippetTriggerIndex::build(
            1, &records,
        )));
        let attempt = ConnectionAttempt {
            id: uuid::Uuid::new_v4(),
            generation: 1,
        };
        let vault_id = uuid::Uuid::new_v4();
        let mut settings = AppSettings::default();
        settings.language = pipit_core::AppLanguage::ZhCn;
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(500.), px(160.)),
                        cx,
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let view = cx.new(|cx| TerminalView::new(id, registry, &settings, cx));
                    view.update(cx, |view, cx| {
                        view.set_snippet_index(index, cx);
                        view.set_command_history(
                            Arc::new(RwLock::new(None)),
                            None,
                            attempt,
                            vault_id,
                            cx,
                        );
                        window.focus(&view.focus_handle, cx);
                    });
                    view
                },
            )
            .unwrap()
        });
        let staged = Arc::new(parking_lot::Mutex::new(Vec::<TerminalViewEvent>::new()));
        let emitted = staged.clone();
        let _subscription = cx.update(|cx| {
            view.update(cx, |_, cx| {
                let entity = cx.entity();
                cx.subscribe(&entity, move |_, _, event: &TerminalViewEvent, _| {
                    emitted.lock().push(event.clone());
                })
            })
        });
        session
            .engine()
            .feed_bytes(b"\x1b]133;A\x07host$ \x1b]133;B\x07");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("item", cx);
            window.render_frame(cx);
            assert!(window.try_find("terminal-command-suggestions").is_none());
        })
        .unwrap();
        session.engine().feed_bytes(b"item");
        session.mark_dirty();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            let popup = window.find("terminal-command-suggestions");
            assert!(popup.visible());
            assert!(popup.bounds().size.height < px(160.));
            window.press("escape", cx);
            window.render_frame(cx);
            assert!(window.try_find("terminal-command-suggestions").is_none());
            let before = transport.writes.lock().len();
            window.press("ctrl-shift-space", cx);
            window.render_frame(cx);
            assert!(window.find("terminal-command-suggestions").visible());
            assert_eq!(transport.writes.lock().len(), before);
            window.press("up", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).selected_suggestion, Some(7));
            assert!(view.read(cx).suggestion_scroll.offset().y < px(0.));
            assert!(window.find("terminal-suggestion-7").visible());
            window.press("escape", cx);
        })
        .unwrap();
        session
            .engine()
            .feed_bytes(b"\r\n\x1b[?2004h\x1b]133;A\x07host$ \x1b]133;B\x07");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("sysinfo", cx);
        })
        .unwrap();
        session.engine().feed_bytes(b"sysinfo");
        let before = transport.writes.lock().len();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            let popup = window.find("terminal-command-suggestions");
            assert!(popup.visible());
            assert!(popup.bounds().size.height <= px(38.));
            let row = window.find("terminal-suggestion-0");
            assert!(row.label().unwrap().contains("echo first…"));
            assert!(row.label().unwrap().contains("3 行"));
            window.press("down", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert_eq!(transport.writes.lock().len(), before + 1);
        let mut expected = vec![0x7f; 7];
        expected.extend_from_slice(b"\x1b[200~echo first\necho second\necho third\x1b[201~");
        assert_eq!(transport.writes.lock().last().unwrap(), &expected);
        let staged = staged.lock();
        assert!(
            !staged
                .iter()
                .any(|event| matches!(event, TerminalViewEvent::StageSnippet(_)))
        );
        assert_eq!(staged.iter().filter(|event|matches!(event,TerminalViewEvent::SnippetUsed{snippet_id,..}if *snippet_id==multi_id)).count(),1);
        drop(staged);
        // Explicit invocation with no match does not send NUL or poison the input line.
        session
            .engine()
            .feed_bytes(b"\r\n\x1b]133;A\x07host$ \x1b]133;B\x07");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("none", cx);
        })
        .unwrap();
        session.engine().feed_bytes(b"none");
        let before = transport.writes.lock().len();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("ctrl-shift-space", cx);
            assert_eq!(transport.writes.lock().len(), before);
            window.press("up", cx);
            assert_eq!(transport.writes.lock().last().unwrap(), b"\x1b[A");
            window.remove_window();
        })
        .unwrap();
    }

    #[test]
    fn multiline_previews_keep_line_count_and_only_the_first_nonempty_line() {
        assert_eq!(
            suggestion_preview("echo first\necho second\n"),
            ("echo first…".into(), 2)
        );
        assert_eq!(suggestion_preview("echo only\n"), ("echo only".into(), 1));
        assert_eq!(
            suggestion_preview("echo first\necho second\necho third"),
            ("echo first…".into(), 3)
        );
        assert_eq!(
            suggestion_preview("\r\necho first\recho second"),
            ("echo first…".into(), 3)
        );
        assert_eq!(
            suggestion_preview("System.out.println()"),
            ("System.out.println()".into(), 1)
        );
    }

    #[test]
    fn popup_stays_inside_small_panes_and_flips_above_the_input_line() {
        for width in [240., 460., 720.] {
            for height in [160., 480.] {
                let cursor_y = height - 24.;
                let (left, top, w, h) =
                    suggestion_popup_bounds(width, height, width - 8., cursor_y, 18., 240.)
                        .unwrap();
                assert!(left >= 0. && left + w <= width);
                assert!(top >= 0. && top + h <= cursor_y);
            }
        }
        assert!(suggestion_popup_bounds(50., 40., 1., 1., 18., 200.).is_none());
    }

    #[::core::prelude::v1::test]
    fn relative_zoom_clamps_within_bounds() {
        assert_eq!(compute_effective_font_size(13.5, 0.0), 13.5);
        assert_eq!(compute_effective_font_size(15.0, 2.0), 17.0);
        assert_eq!(
            compute_effective_font_size(30.0, 10.0),
            AppSettings::MAX_FONT_SIZE
        );
        assert_eq!(
            compute_effective_font_size(10.0, -5.0),
            AppSettings::MIN_FONT_SIZE
        );
    }

    #[::core::prelude::v1::test]
    fn multiline_paste_detection_and_line_count() {
        assert!(!is_multiline_paste("echo hello"));
        assert!(is_multiline_paste("echo a\necho b"));
        assert!(is_multiline_paste("line1\r\nline2"));
        assert_eq!(count_paste_lines(""), 0);
        assert_eq!(count_paste_lines("single"), 1);
        assert_eq!(count_paste_lines("a\nb\nc"), 3);
    }

    #[::core::prelude::v1::test]
    fn scroll_accumulator_preserves_sub_line_pixels_and_resets_on_reversal_or_idle() {
        let mut acc = ScrollAccumulator::default();
        let t0 = Instant::now();
        // Three 6px packets on an 18px line accumulate into exactly 1 line with 0 remainder.
        assert_eq!(
            acc.consume(
                ScrollDelta::Pixels(point(px(0.0), px(-6.0))),
                gpui_kit::TouchPhase::Moved,
                18.0,
                t0,
            ),
            0
        );
        assert_eq!(
            acc.consume(
                ScrollDelta::Pixels(point(px(0.0), px(-6.0))),
                gpui_kit::TouchPhase::Moved,
                18.0,
                t0 + Duration::from_millis(8),
            ),
            0
        );
        assert_eq!(
            acc.consume(
                ScrollDelta::Pixels(point(px(0.0), px(-6.0))),
                gpui_kit::TouchPhase::Moved,
                18.0,
                t0 + Duration::from_millis(16),
            ),
            -1
        );

        // Partial remainder is cleared when scrolling reverses direction or after an idle pause.
        assert_eq!(
            acc.consume(
                ScrollDelta::Pixels(point(px(0.0), px(-12.0))),
                gpui_kit::TouchPhase::Moved,
                18.0,
                t0 + Duration::from_millis(24),
            ),
            0
        );
        assert_eq!(
            acc.consume(
                ScrollDelta::Pixels(point(px(0.0), px(12.0))),
                gpui_kit::TouchPhase::Moved,
                18.0,
                t0 + Duration::from_millis(32),
            ),
            0
        );
        assert_eq!(
            acc.consume(
                ScrollDelta::Pixels(point(px(0.0), px(8.0))),
                gpui_kit::TouchPhase::Moved,
                18.0,
                t0 + Duration::from_millis(40),
            ),
            1
        );
        assert_eq!(
            acc.consume(
                ScrollDelta::Pixels(point(px(0.0), px(12.0))),
                gpui_kit::TouchPhase::Moved,
                18.0,
                t0 + Duration::from_millis(400),
            ),
            0
        );
    }

    #[::core::prelude::v1::test]
    fn normalize_line_wheel_boosts_slow_macos_notches_without_amplifying_other_os() {
        assert_eq!(
            normalize_line_wheel(-0.1, Some(Duration::from_millis(60)), true),
            -1.0
        );
        assert!(
            (normalize_line_wheel(-0.4, Some(Duration::from_millis(8)), true) - -0.6).abs() < 1e-4
        );
        assert_eq!(
            normalize_line_wheel(-3.0, Some(Duration::from_millis(60)), false),
            -3.0
        );
    }

    #[gpui_kit::test]
    fn terminal_tab_and_suggestion_follow_unified_expansion_plan(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt;
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let id = SessionId::new();
        let transport = Arc::new(SuggestionTransport {
            writes: parking_lot::Mutex::new(Vec::new()),
        });
        let session = TerminalSession::spawn(
            id,
            transport.clone(),
            pipit_core::TerminalSize::default(),
            100,
            Default::default(),
            registry.clone(),
            runtime.handle(),
        );
        registry
            .register_terminal(
                pipit_core::SessionMetadata::new_terminal(id, "fixture", "SSH"),
                transport.clone(),
                Some(session.clone()),
            )
            .unwrap();

        let make = |trigger: &str, body: &str| {
            let mut record = pipit_core::SnippetRecord::new(trigger, body);
            record.trigger = Some(trigger.into());
            record
        };
        let records = vec![
            make("gr", "grep {{pat}} app.log"),
            make("grd", "grep {{pat:error}} app.log"),
            make("dup", "cp {{file}} {{file}}.bak"),
            make("nlm", "cd {{dir}}\nls -la"),
            make("mll", "set -e\ngrep {{pat:ok}} app.log"),
        ];
        let index = Arc::new(RwLock::new(pipit_core::SnippetTriggerIndex::build(
            1, &records,
        )));
        let attempt = ConnectionAttempt {
            id: uuid::Uuid::new_v4(),
            generation: 1,
        };
        let vault_id = uuid::Uuid::new_v4();
        let settings = AppSettings::default();
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(500.), px(240.)),
                        cx,
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    let view = cx.new(|cx| TerminalView::new(id, registry, &settings, cx));
                    view.update(cx, |view, cx| {
                        view.set_snippet_index(index, cx);
                        view.set_command_history(
                            Arc::new(RwLock::new(None)),
                            None,
                            attempt,
                            vault_id,
                            cx,
                        );
                        window.focus(&view.focus_handle, cx);
                    });
                    view
                },
            )
            .unwrap()
        });
        let events = Arc::new(parking_lot::Mutex::new(Vec::<TerminalViewEvent>::new()));
        let sink = events.clone();
        let _sub = cx.update(|cx| {
            view.update(cx, |_, cx| {
                let entity = cx.entity();
                cx.subscribe(&entity, move |_, _, event: &TerminalViewEvent, _| {
                    sink.lock().push(event.clone());
                })
            })
        });

        let type_and_tab = |trigger: &str, bp: bool, cx: &mut TestAppContext| {
            session.engine().feed_bytes(if bp {
                b"\r\n\x1b[?2004h\x1b]133;A\x07host$ \x1b]133;B\x07"
            } else {
                b"\r\n\x1b[?2004l\x1b]133;A\x07host$ \x1b]133;B\x07"
            });
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.input(trigger, cx);
            })
            .unwrap();
            session.engine().feed_bytes(trigger.as_bytes());
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.press("tab", cx);
            })
            .unwrap();
        };

        // 1. Single-line 1 param without default -> inline empty + cursor left
        events.lock().clear();
        type_and_tab("gr", false, cx);
        let mut expected = vec![0x7f; 2];
        expected.extend_from_slice(b"grep  app.log");
        expected.extend_from_slice(&b"\x1b[D".repeat(8));
        assert_eq!(transport.writes.lock().last().unwrap(), &expected);
        assert!(
            !events
                .lock()
                .iter()
                .any(|e| matches!(e, TerminalViewEvent::StageSnippet(_)))
        );

        // 2. Single-line 1 param with default (Option A) -> inline default + cursor left
        events.lock().clear();
        type_and_tab("grd", false, cx);
        let mut expected = vec![0x7f; 3];
        expected.extend_from_slice(b"grep error app.log");
        expected.extend_from_slice(&b"\x1b[D".repeat(8));
        assert_eq!(transport.writes.lock().last().unwrap(), &expected);
        assert!(
            !events
                .lock()
                .iter()
                .any(|e| matches!(e, TerminalViewEvent::StageSnippet(_)))
        );

        // 3. Repeated same placeholder name -> StageSnippet (Popover)
        events.lock().clear();
        let before = transport.writes.lock().len();
        type_and_tab("dup", true, cx);
        assert_eq!(transport.writes.lock().len(), before + 3); // only "d", "u", "p"
        assert!(
            events
                .lock()
                .iter()
                .any(|e| matches!(e, TerminalViewEvent::StageSnippet(_)))
        );

        // 4. Non-last-line placeholder -> StageSnippet (Popover)
        events.lock().clear();
        let before = transport.writes.lock().len();
        type_and_tab("nlm", true, cx);
        assert_eq!(transport.writes.lock().len(), before + 3);
        assert!(
            events
                .lock()
                .iter()
                .any(|e| matches!(e, TerminalViewEvent::StageSnippet(_)))
        );

        // 5. Multiline with 1 param on last line + bracketed_paste -> inline paste + cursor left outside \x1b[201~
        events.lock().clear();
        type_and_tab("mll", true, cx);
        let mut expected = vec![0x7f; 3];
        expected.extend_from_slice(b"\x1b[200~set -e\ngrep ok app.log\x1b[201~");
        expected.extend_from_slice(&b"\x1b[D".repeat(8));
        assert_eq!(transport.writes.lock().last().unwrap(), &expected);
        assert!(
            !events
                .lock()
                .iter()
                .any(|e| matches!(e, TerminalViewEvent::StageSnippet(_)))
        );

        // 6. Selecting "dup" from suggestion popup also emits StageSnippet instead of raw {{file}}
        events.lock().clear();
        session
            .engine()
            .feed_bytes(b"\r\n\x1b[?2004h\x1b]133;A\x07host$ \x1b]133;B\x07");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("dup", cx);
        })
        .unwrap();
        session.engine().feed_bytes(b"dup");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            assert!(window.find("terminal-command-suggestions").visible());
            window.press("down", cx);
            window.press("enter", cx);
        })
        .unwrap();
        assert!(
            events
                .lock()
                .iter()
                .any(|e| matches!(e, TerminalViewEvent::StageSnippet(_)))
        );
        cx.update_window(handle, |_, window, _| window.remove_window())
            .unwrap();
    }
}
