use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Sizable, h_flex, v_flex};
use gpui_kit::*;
use pipit_core::{
    ExternalConnection, HostProfile, LinkProtocol, ProtocolConfig, TelnetConfig, VaultRecordMeta,
    parse_external_connection,
};

use crate::i18n::tr;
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
                            "Unlock the workspace to review the external connection link",
                            "请先解锁工作台以确认外部连接请求",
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
                        "Too many pending external connection links",
                        "待处理的外部连接请求过多，已忽略新请求",
                    )
                    .into(),
                );
            }
        } else {
            self.toast_message =
                Some(tr(self.lang(), "Invalid connection link", "连接链接无效").into());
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
        div().w(px(460.0).min(viewport.width - px(32.0)))
            .max_h(viewport.height - px(32.0))
            .p_4()
            .rounded_lg()
            .bg(palette.popover)
            .border_1()
            .border_color(palette.border_subtle)
            .text_color(palette.text_primary)
            .child(v_flex().gap_3()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(tr(lang, "Connect from an external link?", "从外部链接发起连接？")))
                .child(div().text_sm().text_color(palette.text_muted).child(tr(
                    lang,
                    "This request came from another application. Verify the destination before connecting.",
                    "此请求来自其他应用。连接前请核对目标。",
                )))
                .child(v_flex().gap_1().text_sm().children([
                    format!("{}  {}", tr(lang, "Protocol", "协议"), requested.protocol.label()),
                    format!("{}  {}", tr(lang, "Host", "主机"), target.hostname),
                    format!("{}  {}", tr(lang, "Port", "端口"), target.port),
                    format!("{}  {username}", tr(lang, "User", "用户")),
                ]))
                .child(h_flex().justify_end().gap_2()
                    .child(Button::new("external-link-cancel").small().ghost()
                        .label(tr(lang, "Cancel", "取消"))
                        .on_click(cx.listener(|this, _, window, cx| this.dismiss_modal(window, cx))))
                    .child(Button::new("external-link-connect").small().primary()
                        .label(tr(lang, "Connect", "连接"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let Some(ActiveModal::ExternalLink(request)) = this.active_modal.as_ref() else { return; };
                            let request = request.clone();
                            this.dismiss_modal(window, cx);
                            this.connect_external_target(request, window, cx);
                        })))))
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
