use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{SessionMetadata, SessionState};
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

        h_flex()
            .id("terminal-status-bar")
            .w_full()
            .h(px(TERMINAL_STATUS_BAR_HEIGHT_PX))
            .min_w_0()
            .flex_shrink_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .px(px(12.0))
            .gap(px(8.0))
            .bg(p.status_bar)
            .border_t_1()
            .border_color(p.border_hairline)
            .font_family(ui_mono_font())
            .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
            .text_size(p.font_caption())
            .text_color(p.text_muted)
            .child(
                h_flex()
                    .min_w_0()
                    .gap(px(5.0))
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
                row.child(status_text(address).max_w(px(210.0)))
            })
            .child(status_text(meta.protocol_label.clone()))
            .when_some(encoding, |row, encoding| {
                row.child(
                    Button::new("status-character-encoding")
                        .ghost()
                        .xsmall()
                        .h(px(18.0))
                        .px(px(3.0))
                        .font_family(ui_mono_font())
                        .label(encoding.label())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_encoding_menu(id, window, cx)
                        })),
                )
            })
            .when_some(term_type, |row, label| row.child(status_text(label)))
            .child(div().flex_1().min_w_0())
            .when(upload > 0, |row| {
                row.child(status_text(format!("↑ {}/s", format_bytes(upload))))
            })
            .when(download > 0, |row| {
                row.child(status_text(format!("↓ {}/s", format_bytes(download))))
            })
            .child(status_text(dims).flex_shrink_0())
            .child(
                h_flex()
                    .id("status-rec-indicator")
                    .min_w_0()
                    .overflow_hidden()
                    .gap(px(4.0))
                    .rounded(p.radius_badge())
                    .cursor_pointer()
                    .text_color(if is_recording {
                        p.danger_fg
                    } else {
                        p.text_muted
                    })
                    .hover(|s| s.bg(p.hover).text_color(p.text_primary))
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
                    .child(status_text(if is_recording {
                        tr(lang, "Recording", "录制中")
                    } else {
                        tr(lang, "Rec", "录制")
                    })),
            )
            .child(
                h_flex()
                    .id("status-sync-indicator")
                    .min_w_0()
                    .max_w(px(110.0))
                    .overflow_hidden()
                    .gap(px(4.0))
                    .rounded(p.radius_badge())
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover).text_color(p.text_primary))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings_tab(SettingsSection::Cloud, window, cx);
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .child(Icon::new(IconName::RefreshCw).xsmall()),
                    )
                    .child(status_text(sync_status_label(lang, &self.sync_status))),
            )
            .child(
                h_flex()
                    .id("status-theme-indicator")
                    .min_w_0()
                    .max_w(px(136.0))
                    .overflow_hidden()
                    .gap(px(4.0))
                    .rounded(p.radius_badge())
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover).text_color(p.text_primary))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings_tab(SettingsSection::Appearance, window, cx);
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .child(Icon::new(IconName::Palette).xsmall()),
                    )
                    .child(status_text(active_theme_name)),
            )
            .child(
                status_text(format!("{:.1}px", self.settings.font_size))
                    .id("status-font-indicator")
                    .rounded(p.radius_badge())
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover).text_color(p.text_primary))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_settings_tab(SettingsSection::Terminal, window, cx);
                    })),
            )
            .test_support()
    }
}

fn status_text(label: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .truncate()
        .child(label.into())
}
