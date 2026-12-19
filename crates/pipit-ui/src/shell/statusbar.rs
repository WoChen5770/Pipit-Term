use std::sync::Arc;

use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{SessionMetadata, SessionState, SyncStatus};
use pipit_transport::{TransferOperation, TransferState};

use crate::actions::ui_mono_font;
use crate::design_tokens::TERMINAL_STATUS_BAR_HEIGHT_PX;
use crate::i18n::{session_state_label, sync_status_label, tr};
use crate::settings_window::SettingsSection;
use crate::ui_theme::UiSemanticPalette;

use super::AppShell;
use super::drawers::format_bytes;

impl AppShell {
    pub(crate) fn render_status_bar(
        &self,
        meta: &SessionMetadata,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let state_dot = match meta.state {
            SessionState::Running => p.success_dot,
            SessionState::Connecting => p.warning_dot,
            SessionState::Disconnected { .. } => p.danger_dot,
            SessionState::Exited { .. } => p.text_faint,
        };
        let dims = meta
            .terminal_size
            .map(|size| format!("{} × {}", size.cols, size.rows))
            .unwrap_or_else(|| "—".into());
        let id = meta.id;
        let encoding = self
            .registry
            .get(id)
            .and_then(|handle| handle.runtime_as::<pipit_terminal::TerminalSession>())
            .map(|session| session.encoding());
        let destination = meta
            .destination
            .as_ref()
            .map(|target| target.address.clone());
        // SSH and the local PTY advertise this terminal type. Other protocols show their own label.
        let term_type =
            matches!(meta.protocol_label.as_str(), "SSH" | "Local PTY").then_some("xterm-256color");

        let (upload, download) = self
            .transfer_manager
            .list()
            .into_iter()
            .filter(|job| {
                matches!(job.state, TransferState::Running)
                    && meta
                        .destination
                        .as_ref()
                        .is_some_and(|target| job.target.matches(id, target))
            })
            .fold((0_u64, 0_u64), |(up, down), job| match job.operation {
                TransferOperation::Upload { .. }
                | TransferOperation::UploadDirectory { .. }
                | TransferOperation::Stream { upload: true, .. } => {
                    (up.saturating_add(job.bytes_per_second), down)
                }
                TransferOperation::Download { .. }
                | TransferOperation::DownloadDirectory { .. }
                | TransferOperation::Stream { upload: false, .. } => {
                    (up, down.saturating_add(job.bytes_per_second))
                }
                TransferOperation::File(_) => (up, down),
            });
        let is_recording = self.is_active_session_recording();
        let active_theme_name = self.themes.read().active().name.clone();

        let protocol_label: SharedString = if meta.protocol_label == "Local PTY" {
            tr(lang, "Local", "本地终端").into()
        } else {
            meta.protocol_label.clone().into()
        };
        let status_bar_h = p.style.row_height(TERMINAL_STATUS_BAR_HEIGHT_PX, 24.0);
        let item_h = px((20.0 * p.style.font_scale).round());
        let sync_color = match &self.sync_status {
            SyncStatus::Conflict(_) => p.warning_fg,
            SyncStatus::Offline(_) => p.danger_fg,
            _ => p.text_muted,
        };
        let sync_hover_fg = if sync_color == p.text_muted {
            p.text_primary
        } else {
            sync_color
        };
        let sync_label = sync_status_label(lang, &self.sync_status);
        let rec_label = if is_recording {
            tr(lang, "Recording", "录制中")
        } else {
            tr(lang, "Rec", "录制")
        };
        let rec_tooltip = if is_recording {
            tr(lang, "Stop Session Recording", "停止会话录制")
        } else {
            tr(lang, "Start Session Recording", "开始会话录制")
        };
        let sync_tooltip = tr(lang, "Open Cloud Sync Settings", "打开云同步设置");
        let theme_tooltip = tr(lang, "Open Appearance Settings", "打开外观设置");
        let font_tooltip = tr(lang, "Open Terminal Font Settings", "打开终端字体设置");
        let encoding_tooltip = tr(lang, "Change Character Encoding", "切换字符编码");
        let font_size_label = if (self.settings.font_size - self.settings.font_size.round()).abs()
            < 0.05
        {
            format!("{:.0}px", self.settings.font_size.round())
        } else {
            format!("{:.1}px", self.settings.font_size)
        };

        h_flex()
            .id("terminal-status-bar")
            .w_full()
            .h(status_bar_h)
            .min_w_0()
            .flex_shrink_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .items_center()
            .px(px(12.0))
            .gap(px(8.0))
            .bg(p.status_bar)
            .border_t_1()
            .border_color(p.border_hairline)
            .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
            .text_size(p.font_caption())
            .text_color(p.text_muted)
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(state_dot),
                    )
                    .child(
                        status_text(session_state_label(lang, &meta.state))
                            .text_color(p.text_primary),
                    ),
            )
            .when_some(destination, |row, address| {
                row.child(status_sep(&p)).child(
                    status_text(address)
                        .font_family(ui_mono_font())
                        .max_w(px(210.0)),
                )
            })
            .child(status_sep(&p))
            .child(status_text(protocol_label))
            .when_some(encoding, |row, encoding| {
                row.child(
                    Button::new("status-character-encoding")
                        .preserve_layout()
                        .ghost()
                        .xsmall()
                        .h(item_h)
                        .px(px(6.0))
                        .rounded(p.radius_badge())
                        .font_family(ui_mono_font())
                        .label(encoding.label())
                        .tooltip(encoding_tooltip)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_encoding_menu(id, window, cx)
                        })),
                )
            })
            .when_some(term_type, |row, label| {
                row.child(status_text(label).font_family(ui_mono_font()))
            })
            .child(div().flex_1().min_w_0())
            .when(upload > 0, |row| {
                row.child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(2.0))
                        .child(Icon::new(IconName::ArrowUp).xsmall())
                        .child(
                            status_text(format!("{}/s", format_bytes(upload)))
                                .font_family(ui_mono_font()),
                        ),
                )
            })
            .when(download > 0, |row| {
                row.child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(2.0))
                        .child(Icon::new(IconName::ArrowDown).xsmall())
                        .child(
                            status_text(format!("{}/s", format_bytes(download)))
                                .font_family(ui_mono_font()),
                        ),
                )
            })
            .when(upload > 0 || download > 0, |row| row.child(status_sep(&p)))
            .child(
                status_text(dims)
                    .font_family(ui_mono_font())
                    .flex_shrink_0(),
            )
            .child(status_sep(&p))
            .child(
                status_button("status-rec-indicator", item_h, &p, rec_tooltip)
                    .text_color(if is_recording {
                        p.danger_fg
                    } else {
                        p.text_muted
                    })
                    .when(is_recording, |btn| btn.bg(p.danger_bg))
                    .hover(move |s| {
                        if is_recording {
                            s.bg(p.danger_bg.opacity(0.85)).text_color(p.danger_fg)
                        } else {
                            s.bg(p.hover).text_color(p.text_primary)
                        }
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_active_recording(cx);
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(if is_recording {
                                p.danger_dot
                            } else {
                                p.text_faint
                            }),
                    )
                    .child(status_text(rec_label)),
            )
            .child(
                status_button("status-sync-indicator", item_h, &p, sync_tooltip)
                    .max_w(px(120.0))
                    .text_color(sync_color)
                    .hover(move |s| s.bg(p.hover).text_color(sync_hover_fg))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings_tab(SettingsSection::Cloud, window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .child(Icon::new(IconName::RefreshCw).xsmall()),
                    )
                    .child(status_text(sync_label)),
            )
            .child(
                status_button("status-theme-indicator", item_h, &p, theme_tooltip)
                    .max_w(px(144.0))
                    .hover(move |s| s.bg(p.hover).text_color(p.text_primary))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings_tab(SettingsSection::Appearance, window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .child(Icon::new(IconName::Palette).xsmall()),
                    )
                    .child(status_text(active_theme_name)),
            )
            .child(
                status_button("status-font-indicator", item_h, &p, font_tooltip)
                    .hover(move |s| s.bg(p.hover).text_color(p.text_primary))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings_tab(SettingsSection::Terminal, window, cx);
                    }))
                    .child(status_text(font_size_label).font_family(ui_mono_font())),
            )
            .test_support()
    }
}

fn status_button(
    id: &'static str,
    height: Pixels,
    p: &UiSemanticPalette,
    tooltip: &'static str,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .role(Role::Button)
        .aria_label(tooltip)
        .flex_shrink_0()
        .h(height)
        .px(px(6.0))
        .gap(px(4.0))
        .items_center()
        .overflow_hidden()
        .rounded(p.radius_badge())
        .cursor_pointer()
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
}

fn status_sep(p: &UiSemanticPalette) -> Div {
    div()
        .flex_shrink_0()
        .w(px(1.0))
        .h(px(10.0))
        .bg(p.border_hairline)
}

fn status_text(label: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .truncate()
        .child(label.into())
}
