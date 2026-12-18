use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent, PanelInfo, PanelState, TabGroup};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{AppSettings, SessionId, SessionKind, SessionRegistry, SessionState};
use pipit_desktop_gpui::DesktopView;
use pipit_terminal_gpui::{BroadcastTargets, LinkTarget, TerminalView, TerminalViewEvent};

use crate::design_tokens::{FONT_CAPTION_PX, FONT_MICRO_PX, SPACE_1, SPACE_2};
use crate::i18n::tr;
use crate::ui_kit::{StatusChip, env_badge, protocol_badge, status_chip};
use crate::ui_theme::UiSemanticPalette;

/// Events emitted by `SessionPanel` up to `AppShell`.
#[derive(Debug, Clone)]
pub enum SessionPanelEvent {
    SuggestionFailed(String),
    ConfirmSnippetLines(pipit_terminal_gpui::SnippetExpansionRequest),
    SnippetUsed {
        vault_id: uuid::Uuid,
        snippet_id: uuid::Uuid,
    },
    ToggleRecording(SessionId),
    SplitRight(SessionId),
    SplitDown(SessionId),
    ClosePane(SessionId),
    StageSnippet(pipit_terminal_gpui::SnippetExpansionRequest),
    UserActivity(SessionId),
    Focused(SessionId),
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
    TabMenuRequested {
        session_id: SessionId,
        position: Point<Pixels>,
    },
    ToggleSyncPause,
    LeaveSyncGroup(SessionId),
    OpenWorkspacePane(SessionId),
}

/// Dockable workspace panel bound to a `SessionId` in `SessionRegistry`.
///
/// Dispatches rendering by `SessionKind`:
/// - `SessionKind::Terminal` -> `TerminalView` + per-terminal `Cmd+F` search overlay
/// - `SessionKind::Desktop` -> Wave 5 graphical framebuffer placeholder
pub struct SessionPanel {
    session_id: SessionId,
    registry: Arc<SessionRegistry>,
    terminal_view: Option<Entity<TerminalView>>,
    desktop_view: Option<Entity<DesktopView>>,
    focus_handle: FocusHandle,
    is_active: bool,
    is_focused_pane: bool,
    is_split_pane: bool,
    is_broadcast_target: bool,
    is_sync_paused: bool,
    language: pipit_core::ResolvedLanguage,
    // Per-terminal search overlay state
    search_open: bool,
    search_input: Entity<InputState>,
    case_sensitive: bool,
    use_regex: bool,
    match_count: usize,
    active_match: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl SessionPanel {
    pub fn new(
        session_id: SessionId,
        registry: Arc<SessionRegistry>,
        settings: &AppSettings,
        broadcast_targets: BroadcastTargets,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kind = registry
            .get(session_id)
            .map(|h| h.kind())
            .unwrap_or(SessionKind::Terminal);

        let (terminal_view, desktop_view) = match kind {
            SessionKind::Terminal => {
                let reg = Arc::clone(&registry);
                let cfg = settings.clone();
                let tv = cx.new(|cx| {
                    let mut v = TerminalView::new(session_id, reg, &cfg, cx);
                    v.set_broadcast_targets(broadcast_targets);
                    v
                });
                (Some(tv), None)
            }
            SessionKind::Desktop => {
                let reg = Arc::clone(&registry);
                (
                    None,
                    Some(cx.new(|cx| DesktopView::new(session_id, reg, cx))),
                )
            }
            SessionKind::Files => (None, None),
        };

        let focus_handle = terminal_view
            .as_ref()
            .map(|tv| tv.focus_handle(cx))
            .or_else(|| desktop_view.as_ref().map(|dv| dv.focus_handle(cx)))
            .unwrap_or_else(|| cx.focus_handle());

        let lang = settings.language.resolve();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Find in terminal...",
                "在终端中查找...",
            ))
        });

        let mut subscriptions = Vec::new();
        if let Some(ref tv) = terminal_view {
            let tv_sub = cx.subscribe(tv, |_this, _, ev: &TerminalViewEvent, cx| match ev {
                TerminalViewEvent::SuggestionFailed(message) => {
                    cx.emit(SessionPanelEvent::SuggestionFailed(message.clone()))
                }
                TerminalViewEvent::ConfirmSnippetLines(request) => {
                    cx.emit(SessionPanelEvent::ConfirmSnippetLines(request.clone()))
                }
                TerminalViewEvent::StageSnippet(request) => {
                    cx.emit(SessionPanelEvent::StageSnippet(request.clone()))
                }
                TerminalViewEvent::SnippetUsed {
                    vault_id,
                    snippet_id,
                } => {
                    cx.emit(SessionPanelEvent::SnippetUsed {
                        vault_id: *vault_id,
                        snippet_id: *snippet_id,
                    });
                }
                TerminalViewEvent::UserActivity(session_id) => {
                    cx.emit(SessionPanelEvent::UserActivity(*session_id))
                }
                TerminalViewEvent::ConfirmMultilinePaste {
                    session_id,
                    text,
                    line_count,
                } => {
                    cx.emit(SessionPanelEvent::ConfirmMultilinePaste {
                        session_id: *session_id,
                        text: text.clone(),
                        line_count: *line_count,
                    });
                }
                TerminalViewEvent::ContextMenuRequested {
                    session_id,
                    position,
                    block_id,
                } => {
                    cx.emit(SessionPanelEvent::ContextMenuRequested {
                        session_id: *session_id,
                        position: *position,
                        block_id: *block_id,
                    });
                }
                TerminalViewEvent::ActionLinkRequested {
                    session_id,
                    position,
                    target,
                } => {
                    cx.emit(SessionPanelEvent::ActionLinkRequested {
                        session_id: *session_id,
                        position: *position,
                        target: target.clone(),
                    });
                }
                TerminalViewEvent::ClipboardImageFailed(error) => {
                    cx.emit(SessionPanelEvent::ClipboardImageFailed(error.clone()));
                }
            });
            subscriptions.push(tv_sub);
        }
        let sub = cx.subscribe_in(
            &search_input,
            window,
            |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    this.run_search(&query, cx);
                }
                InputEvent::PressEnter { shift, .. } => {
                    if *shift {
                        this.prev_match(cx);
                    } else {
                        this.next_match(cx);
                    }
                    let _ = window;
                }
                _ => {}
            },
        );
        subscriptions.push(sub);

        let focus_sub = cx.on_focus_in(&focus_handle, window, |this, _, cx| {
            cx.emit(SessionPanelEvent::Focused(this.session_id));
        });
        subscriptions.push(focus_sub);

        Self {
            session_id,
            registry,
            terminal_view,
            desktop_view,
            focus_handle,
            is_active: true,
            is_focused_pane: false,
            is_split_pane: false,
            is_broadcast_target: false,
            is_sync_paused: false,
            language: lang,
            search_open: false,
            search_input,
            case_sensitive: false,
            use_regex: false,
            match_count: 0,
            active_match: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn desktop_framebuffer(&self, cx: &App) -> Option<Arc<pipit_desktop::DesktopFrameBuffer>> {
        self.desktop_view
            .as_ref()
            .map(|dv| dv.read(cx).framebuffer())
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn set_pane_focus_state(
        &mut self,
        focused: bool,
        split_pane: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_focused_pane != focused || self.is_split_pane != split_pane {
            self.is_focused_pane = focused;
            self.is_split_pane = split_pane;
            cx.notify();
        }
    }

    pub fn terminal_view(&self) -> Option<&Entity<TerminalView>> {
        self.terminal_view.as_ref()
    }

    pub fn set_snippet_index(
        &mut self,
        index: pipit_terminal_gpui::SharedSnippetIndex,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = &self.terminal_view {
            view.update(cx, |view, cx| view.set_snippet_index(index, cx));
        }
    }

    pub fn set_command_history(
        &mut self,
        history: pipit_terminal_gpui::SharedHistorySnapshot,
        scope: Option<pipit_core::command_history::HistoryScope>,
        attempt: pipit_core::session_history::ConnectionAttempt,
        vault_id: uuid::Uuid,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = &self.terminal_view {
            view.update(cx, |view, cx| {
                view.set_command_history(history, scope, attempt, vault_id, cx)
            });
        }
    }

    pub fn clear_vault_suggestions(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = &self.terminal_view {
            view.update(cx, |view, cx| view.clear_vault_suggestions(cx));
        }
    }

    pub fn set_defer_resize(&mut self, defer: bool, cx: &mut Context<Self>) {
        if let Some(ref tv) = self.terminal_view {
            tv.update(cx, |v, cx| v.set_defer_resize(defer, cx));
        }
    }

    pub fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_open {
            self.close_search(window, cx);
        } else {
            self.search_open = true;
            let input_focus = self.search_input.focus_handle(cx);
            window.focus(&input_focus, cx);
            cx.notify();
        }
    }

    pub fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_open {
            return;
        }
        self.search_open = false;
        self.match_count = 0;
        self.active_match = None;
        if let Some(ref tv) = self.terminal_view {
            tv.update(cx, |v, cx| v.clear_search(cx));
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn run_search(&mut self, query: &str, cx: &mut Context<Self>) {
        if let Some(ref tv) = self.terminal_view {
            let (total, active) = tv.update(cx, |v, cx| {
                v.search(query, self.case_sensitive, self.use_regex, cx)
            });
            self.match_count = total;
            self.active_match = active;
            cx.notify();
        }
    }

    fn next_match(&mut self, cx: &mut Context<Self>) {
        if let Some(ref tv) = self.terminal_view
            && let Some((idx, total)) = tv.update(cx, |v, cx| v.next_match(cx))
        {
            self.active_match = Some(idx);
            self.match_count = total;
            cx.notify();
        }
    }

    fn prev_match(&mut self, cx: &mut Context<Self>) {
        if let Some(ref tv) = self.terminal_view
            && let Some((idx, total)) = tv.update(cx, |v, cx| v.prev_match(cx))
        {
            self.active_match = Some(idx);
            self.match_count = total;
            cx.notify();
        }
    }

    pub fn apply_settings(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        self.language = settings.language.resolve();
        if let Some(ref tv) = self.terminal_view {
            tv.update(cx, |v, cx| v.apply_settings(settings, cx));
        }
        cx.notify();
    }

    pub fn paste_text_confirmed(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(ref tv) = self.terminal_view {
            tv.update(cx, |v, cx| v.paste_text_confirmed(text, cx));
        }
    }

    pub fn copy_selection(&self, cx: &mut Context<Self>) {
        if let Some(ref tv) = self.terminal_view {
            tv.update(cx, |v, cx| {
                let _ = v.copy_selection(cx);
            });
        }
    }

    pub fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(ref tv) = self.terminal_view {
            tv.update(cx, |v, cx| v.paste_clipboard(cx));
        }
    }

    pub fn clear_scrollback(&mut self, cx: &mut Context<Self>) {
        if let Some(ref tv) = self.terminal_view {
            tv.update(cx, |v, cx| v.clear_scrollback(cx));
        }
    }

    pub fn set_broadcast_target(&mut self, active: bool, paused: bool, cx: &mut Context<Self>) {
        if self.is_broadcast_target != active || self.is_sync_paused != paused {
            self.is_broadcast_target = active;
            self.is_sync_paused = paused;
            cx.notify();
        }
    }

    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        if let Some(ref tv) = self.terminal_view {
            tv.update(cx, |v, cx| v.zoom_in(cx));
        }
    }

    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        if let Some(ref tv) = self.terminal_view {
            tv.update(cx, |v, cx| v.zoom_out(cx));
        }
    }

    pub fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        if let Some(ref tv) = self.terminal_view {
            tv.update(cx, |v, cx| v.reset_zoom(cx));
        }
    }

    fn render_search_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let match_label = match (self.active_match, self.match_count) {
            (Some(idx), total) if total > 0 => format!("{}/{}", idx + 1, total),
            _ => "0/0".to_string(),
        };
        let case_active = self.case_sensitive;
        let regex_active = self.use_regex;

        h_flex()
            .id("terminal-search-overlay")
            .absolute()
            .top(px(8.0))
            .right(px(8.0))
            .max_w(relative(0.95))
            .overflow_hidden()
            .gap(px(4.0))
            .px(px(8.0))
            .py(px(5.0))
            .rounded(palette.radius_control())
            .bg(palette.popover)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_md()
            .items_center()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.as_str() == "escape" {
                    this.close_search(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(90.0))
                    .w(px(180.0))
                    .max_w(px(200.0))
                    .child(Input::new(&self.search_input).small()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .min_w(px(34.0))
                    .text_center()
                    .whitespace_nowrap()
                    .child(match_label),
            )
            .child(
                div().flex_shrink_0().child(
                    Button::new("search-case-toggle")
                        .xsmall()
                        .map(|b| if case_active { b.primary() } else { b.ghost() })
                        .label("Aa")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.case_sensitive = !this.case_sensitive;
                            let q = this.search_input.read(cx).value().to_string();
                            this.run_search(&q, cx);
                        })),
                ),
            )
            .child(
                div().flex_shrink_0().child(
                    Button::new("search-regex-toggle")
                        .xsmall()
                        .map(|b| if regex_active { b.primary() } else { b.ghost() })
                        .label(".*")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.use_regex = !this.use_regex;
                            let q = this.search_input.read(cx).value().to_string();
                            this.run_search(&q, cx);
                        })),
                ),
            )
            .child(
                div().flex_shrink_0().child(
                    Button::new("search-prev")
                        .xsmall()
                        .ghost()
                        .icon(IconName::ChevronUp)
                        .on_click(cx.listener(|this, _, _, cx| this.prev_match(cx))),
                ),
            )
            .child(
                div().flex_shrink_0().child(
                    Button::new("search-next")
                        .xsmall()
                        .ghost()
                        .icon(IconName::ChevronDown)
                        .on_click(cx.listener(|this, _, _, cx| this.next_match(cx))),
                ),
            )
            .child(
                div().flex_shrink_0().child(
                    Button::new("search-close")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Close)
                        .on_click(cx.listener(|this, _, window, cx| this.close_search(window, cx))),
                ),
            )
    }
}

impl EventEmitter<PanelEvent> for SessionPanel {}
impl EventEmitter<SessionPanelEvent> for SessionPanel {}

impl Focusable for SessionPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for SessionPanel {
    fn panel_name(&self) -> &'static str {
        "SessionPanel"
    }

    fn dump(&self, _cx: &App) -> PanelState {
        PanelState {
            panel_name: self.panel_name().into(),
            children: Vec::new(),
            info: PanelInfo::Panel(serde_json::to_value(self.session_id).expect("session UUID")),
        }
    }

    fn closable(&self, _cx: &App) -> bool {
        true
    }

    fn set_active(&mut self, active: bool, _window: &mut Window, cx: &mut Context<Self>) {
        // `BasePanel::set_active` only reflects visibility inside its TabGroup.
        // In split layouts, every visible pane is active simultaneously, so
        // focusing or emitting `Focused` here would steal focus from the newly
        // created/clicked split pane during `DockArea::reconcile`.
        if self.is_active != active {
            self.is_active = active;
            cx.notify();
        }
    }

    fn on_added_to(
        &mut self,
        _group: WeakEntity<TabGroup>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    /// Called ONLY when the panel leaves the dock for good (closed).
    /// Dragging across split groups never invokes `on_removed`, guaranteeing zero disconnects.
    fn on_removed(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        let _ = self.registry.close_session(self.session_id);
    }
}

impl Panel for SessionPanel {
    // Return `None` so `gpui-component`'s TabGroup renders our custom `title()` element
    // including the session status indicator dot alongside the truncated title.
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        None
    }

    fn title(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let meta = self.registry.get(self.session_id).map(|h| h.metadata());
        let (title, destination, color, dot_color) = meta
            .map(|m| {
                let dot = match m.state {
                    SessionState::Running => palette.success_dot,
                    SessionState::Connecting => palette.warning_dot,
                    SessionState::Disconnected { .. } => palette.danger_dot,
                    SessionState::Exited { .. } => palette.text_muted,
                };
                (
                    m.display_title().to_owned(),
                    m.destination.map(|target| target.address),
                    m.tab_color,
                    dot,
                )
            })
            .unwrap_or_else(|| ("Terminal".to_string(), None, None, palette.text_muted));

        h_flex()
            .id(SharedString::from(format!(
                "pane-title-{}",
                self.session_id
            )))
            .min_w_0()
            .max_w(px(180.0))
            .overflow_hidden()
            .gap(px(6.0))
            .items_center()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.emit(SessionPanelEvent::TabMenuRequested {
                        session_id: this.session_id,
                        position: event.position,
                    });
                    cx.stop_propagation();
                }),
            )
            .when_some(color, |row, color| {
                row.child(
                    div()
                        .size(px(7.0))
                        .rounded(palette.radius_indicator())
                        .bg(rgb(color.to_u32())),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(dot_color),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .truncate()
                    .text_xs()
                    .text_color(palette.text_primary)
                    .child(title),
            )
            .when_some(destination, |row, address| row.aria_label(address))
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }

    fn title_bar(&self, _cx: &App) -> bool {
        true
    }
}

impl Render for SessionPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        // One constant hairline frame. Thickness never changes on focus / broadcast toggles,
        // only the tint does, so the inner terminal `(cols, rows)` grid can never jitter.
        let frame_border = if self.is_broadcast_target {
            palette.broadcast_border
        } else if self.is_split_pane && self.is_focused_pane {
            palette.accent_line
        } else {
            Hsla::transparent_black()
        };

        if let Some(metadata) = self
            .registry
            .get(self.session_id)
            .map(|entry| entry.metadata())
            && metadata.protocol_label == "Workspace"
        {
            let lang = self.language;
            return v_flex()
                .size_full()
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .bg(palette.term_bg)
                .border_1()
                .border_color(frame_border)
                .child(self.render_pane_header(Some(&metadata), &palette, cx))
                .child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .w_full()
                        .overflow_hidden()
                        .items_center()
                        .justify_center()
                        .gap(px(SPACE_2))
                        .bg(palette.term_bg)
                        .child(
                            div()
                                .max_w(relative(0.9))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .truncate()
                                .text_size(px(FONT_CAPTION_PX))
                                .text_color(palette.text_muted)
                                .child(metadata.title.clone()),
                        )
                        .child(
                            Button::new("workspace-pane-open")
                                .outline()
                                .small()
                                .label(tr(lang, "Connect", "连接"))
                                .on_click(cx.listener(|panel, _, _, cx| {
                                    cx.emit(SessionPanelEvent::OpenWorkspacePane(panel.session_id))
                                })),
                        ),
                )
                .into_any_element();
        }

        let metadata = self
            .registry
            .get(self.session_id)
            .map(|entry| entry.metadata());

        if let Some(ref tv) = self.terminal_view {
            let mut viewport = div()
                .relative()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .w_full()
                .overflow_hidden()
                .bg(palette.term_bg)
                .child(tv.clone());
            if self.is_broadcast_target || self.is_sync_paused {
                let lang = self.language;
                let paused = self.is_sync_paused;
                // Anchor top-left so it never collides with the top-right Cmd+F search overlay.
                viewport = viewport.child(
                    h_flex()
                        .absolute()
                        .top(px(SPACE_2))
                        .left(px(SPACE_2))
                        .px(px(SPACE_2))
                        .py(px(2.0))
                        .rounded(palette.radius_badge())
                        .bg(palette.broadcast_btn_bg)
                        .text_color(palette.broadcast_btn_fg)
                        .text_size(px(FONT_MICRO_PX))
                        .font_weight(FontWeight::SEMIBOLD)
                        .whitespace_nowrap()
                        .gap(px(SPACE_1))
                        .items_center()
                        .occlude()
                        .child(if paused {
                            tr(lang, "Sync Paused", "同步已暂停")
                        } else {
                            tr(lang, "Sync Input", "同步输入")
                        })
                        .child(
                            Button::new("sync-pane-pause")
                                .ghost()
                                .xsmall()
                                .label(if paused {
                                    tr(lang, "Resume", "恢复")
                                } else {
                                    tr(lang, "Pause", "暂停")
                                })
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(SessionPanelEvent::ToggleSyncPause);
                                })),
                        )
                        .child(
                            Button::new("sync-pane-leave")
                                .ghost()
                                .xsmall()
                                .label(tr(lang, "Leave", "退出"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(SessionPanelEvent::LeaveSyncGroup(this.session_id));
                                })),
                        ),
                );
            }
            if self.search_open {
                viewport = viewport.child(self.render_search_overlay(cx));
            }
            // Fixed 1px hairline frame on the pane container itself so inner terminal
            // `(cols, rows)` never jitter and corners stay crisp with no double-border artifact.
            return v_flex()
                .relative()
                .size_full()
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .bg(palette.term_bg)
                .border_1()
                .border_color(frame_border)
                .child(self.render_pane_header(metadata.as_ref(), &palette, cx))
                .child(viewport)
                .into_any_element();
        }

        if let Some(ref dv) = self.desktop_view {
            return v_flex()
                .size_full()
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .bg(palette.canvas)
                .border_1()
                .border_color(frame_border)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .w_full()
                        .overflow_hidden()
                        .child(dv.clone()),
                )
                .into_any_element();
        }

        v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .bg(palette.canvas)
            .child(self.render_pane_header(metadata.as_ref(), &palette, cx))
            .into_any_element()
    }
}

impl SessionPanel {
    /// Compact `36px` Obsidian Aurora pane header: status dot, title, protocol + environment
    /// badges, then the `28px` Split / Record controls pinned to the trailing edge.
    fn render_pane_header(
        &self,
        metadata: Option<&pipit_core::SessionMetadata>,
        palette: &UiSemanticPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let lang = self.language;
        let recording = self
            .registry
            .get(self.session_id)
            .and_then(|handle| handle.runtime_as::<pipit_terminal::TerminalSession>())
            .is_some_and(|session| session.is_recording());

        let (dot, protocol, env_label) =
            metadata.map_or((palette.text_muted, "Local PTY".to_owned(), None), |m| {
                let dot = match m.state {
                    SessionState::Running => palette.success_dot,
                    SessionState::Connecting => palette.warning_dot,
                    SessionState::Disconnected { .. } => palette.danger_dot,
                    SessionState::Exited { .. } => palette.text_muted,
                };
                let env = m
                    .group
                    .as_deref()
                    .filter(|group| {
                        crate::design_tokens::environment_colors(group, palette.is_dark).is_some()
                    })
                    .map(|group| group.to_owned());
                (dot, m.protocol_label.clone(), env)
            });

        h_flex()
            .id(SharedString::from(format!(
                "session-pane-header-{}",
                self.session_id
            )))
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .h(px(36.0))
            .px(px(SPACE_2))
            .gap(px(SPACE_2))
            .items_center()
            .justify_between()
            .bg(if self.is_split_pane && self.is_focused_pane {
                palette.bg_2
            } else {
                palette.sidebar
            })
            .border_b_1()
            .border_color(palette.border_hairline)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus_handle, cx);
                }),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .items_center()
                    .child(div().flex_shrink_0().size(px(6.0)).rounded_full().bg(dot))
                    .child(protocol_badge(&protocol, palette))
                    .when_some(env_label, |row, env| row.child(env_badge(&env, palette)))
                    .when(recording, |row| {
                        row.child(status_chip(
                            tr(lang, "REC", "录制中"),
                            StatusChip::Error,
                            palette,
                        ))
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(SPACE_1))
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!(
                            "pane-header-split-{}",
                            self.session_id
                        )))
                        .ghost()
                        .xsmall()
                        .icon(IconName::PanelLeftOpen)
                        .tooltip(tr(lang, "Split Right", "向右分屏"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.emit(SessionPanelEvent::SplitRight(this.session_id));
                        })),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "pane-header-split-down-{}",
                            self.session_id
                        )))
                        .ghost()
                        .xsmall()
                        .icon(IconName::PanelBottomOpen)
                        .tooltip(tr(lang, "Split Down", "向下分屏"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.emit(SessionPanelEvent::SplitDown(this.session_id));
                        })),
                    )
                    .when(self.terminal_view.is_some(), |row| {
                        row.child(
                            Button::new(SharedString::from(format!(
                                "pane-header-record-{}",
                                self.session_id
                            )))
                            .ghost()
                            .xsmall()
                            .label(if recording { "■" } else { "●" })
                            .tooltip(if recording {
                                tr(lang, "Stop Recording", "停止录制")
                            } else {
                                tr(lang, "Start Recording", "开始录制")
                            })
                            .on_click(cx.listener(
                                |this, _, _, cx| {
                                    cx.emit(SessionPanelEvent::ToggleRecording(this.session_id));
                                },
                            )),
                        )
                    })
                    .when(self.is_split_pane, |row| {
                        row.child(
                            Button::new(SharedString::from(format!(
                                "pane-header-close-{}",
                                self.session_id
                            )))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip(tr(lang, "Close Pane", "关闭窗格"))
                            .on_click(cx.listener(
                                |this, _, _, cx| {
                                    cx.emit(SessionPanelEvent::ClosePane(this.session_id));
                                },
                            )),
                        )
                    }),
            )
    }
}
