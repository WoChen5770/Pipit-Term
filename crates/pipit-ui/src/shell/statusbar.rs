use std::sync::Arc;

use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{SessionMetadata, SyncStatus};
use pipit_transport::{TransferOperation, TransferState};

use crate::actions::ui_mono_font;
use crate::design_tokens::TERMINAL_STATUS_BAR_HEIGHT_PX;
use crate::i18n::{sync_status_label, tr};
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
        let active_theme_name = self.themes.read().active().name.clone();

        let cloud_snapshot = crate::cloud_sync::CloudSyncRuntime::shared_or_detached(cx).snapshot();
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
        let sync_label: SharedString = if cloud_snapshot.enabled_count > 1 {
            match &self.sync_status {
                SyncStatus::Conflict(count) => {
                    if lang.is_zh() {
                        format!("同步冲突 ({count})")
                    } else {
                        format!("Conflict ({count})")
                    }
                    .into()
                }
                SyncStatus::Offline(_) => {
                    let ok = cloud_snapshot.synced_count;
                    let total = cloud_snapshot.enabled_count;
                    if lang.is_zh() {
                        format!("部分异常 ({ok}/{total})")
                    } else {
                        format!("Sync Error ({ok}/{total})")
                    }
                    .into()
                }
                SyncStatus::Synced => {
                    let total = cloud_snapshot.enabled_count;
                    if lang.is_zh() {
                        format!("已同步 ({total})")
                    } else {
                        format!("Synced ({total})")
                    }
                    .into()
                }
                SyncStatus::Syncing => sync_status_label(lang, &self.sync_status).into(),
                SyncStatus::Disabled => {
                    let total = cloud_snapshot.enabled_count;
                    if lang.is_zh() {
                        format!("云同步 ({total})")
                    } else {
                        format!("Sync ({total})")
                    }
                    .into()
                }
            }
        } else {
            sync_status_label(lang, &self.sync_status).into()
        };
        let sync_tooltip: SharedString = if cloud_snapshot.enabled_count > 0 {
            let mut lines = Vec::with_capacity(cloud_snapshot.enabled_count + 1);
            for state in cloud_snapshot.destinations.values() {
                if !state.destination.enabled {
                    continue;
                }
                let st_label = sync_status_label(lang, &state.status);
                lines.push(format!("{}: {}", state.destination.display_name(), st_label));
            }
            lines.push(tr(lang, "Open Cloud Sync Settings", "打开云同步设置").to_owned());
            lines.join("\n").into()
        } else {
            tr(lang, "Open Cloud Sync Settings", "打开云同步设置").into()
        };
        let theme_tooltip = tr(lang, "Switch Theme", "切换主题");
        let font_tooltip = tr(lang, "Change Font Size", "切换字体大小");
        let encoding_tooltip = tr(lang, "Change Character Encoding", "切换字符编码");
        let font_size_label = super::modals::format_font_size_label(self.settings.font_size);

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
            .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
            .text_size(p.font_caption())
            .text_color(p.text_muted)
            .when_some(encoding, |row, encoding| {
                let enc_slot = self.status_bar_anchors.encoding.clone();
                row.child(
                    div().relative().flex_shrink_0().child(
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
                    .child(track_bounds(enc_slot)),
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
                status_button_dyn("status-sync-indicator", item_h, &p, sync_tooltip)
                    .max_w(px(148.0))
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
                    .relative()
                    .max_w(px(144.0))
                    .hover(move |s| s.bg(p.hover).text_color(p.text_primary))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_theme_menu(window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .child(Icon::new(IconName::Palette).xsmall()),
                    )
                    .child(status_text(active_theme_name))
                    .child(track_bounds(self.status_bar_anchors.theme.clone())),
            )
            .child(
                status_button("status-font-indicator", item_h, &p, font_tooltip)
                    .relative()
                    .hover(move |s| s.bg(p.hover).text_color(p.text_primary))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_font_size_menu(window, cx);
                    }))
                    .child(status_text(font_size_label).font_family(ui_mono_font()))
                    .child(track_bounds(self.status_bar_anchors.font_size.clone())),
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
    status_button_dyn(id, height, p, tooltip.into())
}

fn status_button_dyn(
    id: &'static str,
    height: Pixels,
    p: &UiSemanticPalette,
    tooltip: SharedString,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .role(Role::Button)
        .aria_label(tooltip.clone())
        .flex_shrink_0()
        .h(height)
        .px(px(6.0))
        .gap(px(4.0))
        .items_center()
        .overflow_hidden()
        .rounded(p.radius_badge())
        .cursor_pointer()
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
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

fn track_bounds(slot: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            slot.set(Some(bounds));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}
