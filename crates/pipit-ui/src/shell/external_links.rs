use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::*;
use pipit_core::{
    ExternalConnection, HostProfile, LinkProtocol, ProtocolConfig, TelnetConfig, VaultRecordMeta,
    parse_external_connection,
};
use pipit_ui_controls::Button;

use crate::actions::ui_mono_font;
use crate::design_tokens::{MODAL_WIDTH_MD_PX, SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::ui_kit::{
    inset_group_card, inset_group_divider, modal_header_title, modal_shell, protocol_badge,
};
use crate::ui_theme::UiSemanticPalette;

use super::{ActiveModal, AppShell};

impl AppShell {
    pub fn queue_external_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let user =
            std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" }).unwrap_or_default();
        if let Some(target) = parse_external_connection(url, &user) {
            if self.external_links.len() < 8 {
                self.external_links.push_back(target);
                if self.workspace_ui_locked() {
                    self.toast_message = Some(
                        tr(
                            self.lang(),
                            "Unlock the workspace to review the external connection link.",
                            "请先解锁工作台，再确认外部连接请求。",
                        )
                        .into(),
                    );
                } else {
                    self.present_external_link(window, cx);
                }
                window.activate_window();
            } else {
                self.toast_message = Some(
                    tr(
                        self.lang(),
                        "Too many pending external connection links.",
                        "待处理的外部连接请求过多，已忽略新请求。",
                    )
                    .into(),
                );
            }
        } else {
            self.toast_message =
                Some(tr(self.lang(), "Invalid connection link.", "连接链接无效。").into());
        }
        cx.notify();
    }

    pub(super) fn present_external_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.workspace_ui_locked()
            && self.active_modal.is_none()
            && let Some(target) = self.external_links.pop_front()
        {
            self.active_context_menu = None;
            self.active_modal = Some(ActiveModal::ExternalLink(target));
            window.focus(&self.focus_handle, cx);
        }
    }

    pub(super) fn render_external_link(
        &self,
        requested: &ExternalConnection,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let target = &requested.target;
        let username = if target.username.is_empty() {
            tr(lang, "Unspecified", "未指定")
        } else {
            &target.username
        };
        let detail_row = |label: &str, value: AnyElement| {
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap(px(SPACE_3))
                .px(px(SPACE_3))
                .py(px(SPACE_2))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(label.to_owned()),
                )
                .child(value)
        };
        let mono_value = |text: String| {
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .truncate()
                .font_family(ui_mono_font())
                .text_size(palette.font_item())
                .text_color(palette.text_primary)
                .child(text)
                .into_any_element()
        };
        let header = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(SPACE_2))
            .child(
                Icon::new(IconName::ExternalLink)
                    .small()
                    .flex_shrink_0()
                    .text_color(palette.text_secondary),
            )
            .child(modal_header_title(
                tr(
                    lang,
                    "Connect from an external link?",
                    "从外部链接发起连接？",
                ),
                &palette,
            ));
        let body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_3))
            .child(
                div()
                    .text_size(palette.font_body())
                    .line_height(palette.style.line_height(19.0))
                    .text_color(palette.text_muted)
                    .child(tr(
                        lang,
                        "This request came from another application. Verify the destination before connecting.",
                        "此请求来自其他应用。连接前请核对目标。",
                    )),
            )
            .child(
                inset_group_card(&palette)
                    .child(detail_row(
                        tr(lang, "Protocol", "协议"),
                        protocol_badge(requested.protocol.label(), &palette).into_any_element(),
                    ))
                    .child(inset_group_divider(&palette))
                    .child(detail_row(
                        tr(lang, "Host", "主机"),
                        mono_value(target.hostname.clone()),
                    ))
                    .child(inset_group_divider(&palette))
                    .child(detail_row(
                        tr(lang, "Port", "端口"),
                        mono_value(target.port.to_string()),
                    ))
                    .child(inset_group_divider(&palette))
                    .child(detail_row(
                        tr(lang, "User", "用户"),
                        mono_value(username.to_owned()),
                    )),
            );
        let footer = h_flex()
            .w_full()
            .justify_end()
            .gap(px(SPACE_2))
            .child(
                Button::new("external-link-cancel")
                    .small()
                    .ghost()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|this, _, window, cx| this.dismiss_modal(window, cx))),
            )
            .child(
                Button::new("external-link-connect")
                    .small()
                    .primary()
                    .label(tr(lang, "Connect", "连接"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let Some(ActiveModal::ExternalLink(request)) = this.active_modal.as_ref()
                        else {
                            return;
                        };
                        let request = request.clone();
                        this.dismiss_modal(window, cx);
                        this.connect_external_target(request, window, cx);
                    })),
            );
        modal_shell(
            "external-link-scroll",
            px(MODAL_WIDTH_MD_PX),
            viewport,
            &palette,
            header,
            body,
            Some(footer.into_any_element()),
        )
        .text_color(palette.text_primary)
        .into_any_element()
    }

    fn connect_external_target(
        &mut self,
        request: ExternalConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        let title = request.target.display_label();
        match request.protocol {
            LinkProtocol::Ssh => {
                let mut config = request.target.to_ssh_config();
                config.keepalive_secs = self.settings.ssh_defaults.default_keepalive_secs;
                self.launch_ssh_session(title, None, config, None, true, false, window, cx);
            }
            LinkProtocol::Telnet => {
                let mut meta = VaultRecordMeta::new(uuid::Uuid::nil());
                meta.id = uuid::Uuid::nil();
                let profile = HostProfile {
                    meta,
                    name: title,
                    group_id: None,
                    tags: Vec::new(),
                    protocol: ProtocolConfig::Telnet(TelnetConfig::new(
                        request.target.hostname,
                        request.target.port,
                    )),
                    appearance: Default::default(),
                    notes: None,
                };
                self.launch_saved_host(&profile, window, cx);
            }
        }
    }
}
