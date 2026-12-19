use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::{Disableable, Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{AuthMethod, CoreError, SecretText, SessionId, SessionKind};
use pipit_terminal::TerminalSession;
use uuid::Uuid;

use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3};
use crate::i18n::tr;
use crate::ui_kit::{
    env_badge, inset_group_card, inset_group_divider, kbd_cap, modal_shell, protocol_badge,
};
use crate::ui_theme::UiSemanticPalette;

use super::drawers::RightRailTool;
use super::{ActiveModal, AppShell};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CredentialFillSource {
    Credential(Uuid),
    HostPassword(Uuid),
    HostOtp(Uuid),
}

impl AppShell {
    pub(crate) fn open_credential_fill(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace_ui_unlocked() {
            self.open_vault_modal(window, cx);
            return;
        }
        if !self.registry.get(session_id).is_some_and(|session| {
            session.kind() == SessionKind::Terminal && session.metadata().state.is_active()
        }) {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "Choose a connected terminal first",
                    "请先选择已连接的终端",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        self.dismiss_modal(window, cx);
        self.active_modal = Some(ActiveModal::CredentialFill {
            session_id,
            selected: None,
        });
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn credential_choices(&self) -> Vec<(CredentialFillSource, String)> {
        let mut choices = Vec::new();
        for credential in self.vault.list_credentials().unwrap_or_default() {
            if matches!(credential.auth, AuthMethod::Password { .. }) {
                choices.push((
                    CredentialFillSource::Credential(credential.meta.id),
                    credential.name,
                ));
            }
        }
        for host in self.vault.list_hosts().unwrap_or_default() {
            if let Some(ssh) = host.try_ssh_config() {
                if matches!(ssh.auth, AuthMethod::Password { .. }) {
                    choices.push((
                        CredentialFillSource::HostPassword(host.meta.id),
                        format!("{} · {}", host.name, tr(self.lang(), "Password", "密码")),
                    ));
                }
                if ssh.totp.is_some() {
                    choices.push((
                        CredentialFillSource::HostOtp(host.meta.id),
                        format!("{} · OTP", host.name),
                    ));
                }
            }
        }
        choices.sort_by(|a, b| a.1.cmp(&b.1));
        choices
    }

    pub(crate) fn move_credential_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let choices = self.credential_choices();
        let Some(ActiveModal::CredentialFill { selected, .. }) = self.active_modal.as_mut() else {
            return;
        };
        if choices.is_empty() {
            return;
        }
        let index =
            selected.and_then(|value| choices.iter().position(|(source, _)| *source == value));
        let next = index.map_or(if delta > 0 { 0 } else { choices.len() - 1 }, |index| {
            (index as isize + delta).rem_euclid(choices.len() as isize) as usize
        });
        *selected = Some(choices[next].0);
        cx.notify();
    }

    pub(crate) fn confirm_credential_fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ActiveModal::CredentialFill {
            session_id,
            selected: Some(source),
        }) = self.active_modal
        else {
            return;
        };
        let Some(session) = self
            .registry
            .get(session_id)
            .filter(|session| session.metadata().state.is_active())
            .and_then(|session| session.runtime_as::<TerminalSession>())
        else {
            return;
        };
        let fill_password = |auth: &AuthMethod| match auth {
            AuthMethod::Password { password } => {
                session.write_sensitive(password.expose().as_bytes())
            }
            _ => Err(CoreError::Transport(
                "selected entry is not a password".to_string(),
            )),
        };
        let result = match source {
            CredentialFillSource::Credential(id) => self
                .vault
                .with_credential(id, |credential| fill_password(&credential.auth)),
            CredentialFillSource::HostPassword(id) => self.vault.with_host(id, |host| {
                host.try_ssh_config()
                    .ok_or_else(|| CoreError::Transport("host has no SSH credential".to_string()))
                    .and_then(|ssh| fill_password(&ssh.auth))
            }),
            CredentialFillSource::HostOtp(id) => self.vault.with_host(id, |host| {
                let totp = host
                    .try_ssh_config()
                    .and_then(|ssh| ssh.totp.as_ref())
                    .ok_or_else(|| CoreError::Transport("host has no OTP item".to_string()))?;
                let code = SecretText::new(pipit_transport::generate_totp_code(totp)?);
                if !(6..=8).contains(&code.expose().len())
                    || !code.expose().bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(CoreError::Transport(
                        "OTP item must generate 6 to 8 digits".to_string(),
                    ));
                }
                session.write_sensitive(code.expose().as_bytes())
            }),
        };
        match result {
            Ok(Ok(())) => {
                self.dismiss_modal(window, cx);
                self.select_session_tab(session_id, window, cx);
                self.restore_workspace_focus(window, cx);
            }
            _ => {
                self.toast_message = Some(
                    tr(
                        self.lang(),
                        "Credential fill failed. Check the workspace and target session.",
                        "凭据填充失败，请检查工作台与目标会话。",
                    )
                    .to_string(),
                )
            }
        }
        cx.notify();
    }

    pub(crate) fn render_credential_fill(
        &self,
        session_id: SessionId,
        selected: Option<CredentialFillSource>,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let target = self
            .registry
            .get(session_id)
            .map(|session| session.metadata().title)
            .unwrap_or_default();
        let choices = self.credential_choices();
        let recording = self
            .registry
            .get(session_id)
            .and_then(|session| session.runtime_as::<TerminalSession>())
            .is_some_and(|session| session.is_recording());
        // Prompt source line: which session/prompt is asking for the credential.
        let meta = self
            .registry
            .get(session_id)
            .map(|session| session.metadata());
        let source_line = meta
            .as_ref()
            .map(|m| m.title.clone())
            .unwrap_or_else(|| target.clone());
        let environment = meta
            .as_ref()
            .map(|m| m.protocol_label.clone())
            .unwrap_or_default();
        let env_label = meta
            .as_ref()
            .and_then(|m| m.group.as_deref())
            .filter(|group| {
                crate::design_tokens::environment_colors(group, palette.is_dark).is_some()
            })
            .map(str::to_owned);
        let header = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(2.0))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .truncate()
                            .text_size(palette.font_subtitle())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(lang, "Fill a credential", "填充凭据")),
                    )
                    .when(!environment.is_empty(), |row| {
                        row.child(protocol_badge(&environment, &palette))
                    })
                    .when_some(env_label, |row, label| {
                        row.child(env_badge(&label, &palette))
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .whitespace_nowrap()
                    .truncate()
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(format!(
                        "{} · {source_line}",
                        tr(lang, "Prompt", "提示来源")
                    )),
            );
        let mut body = v_flex().w_full().min_w_0().gap(px(SPACE_2));
        if choices.is_empty() {
            body = body.child(
                v_flex()
                    .w_full()
                    .py(px(SPACE_3))
                    .items_center()
                    .justify_center()
                    .text_center()
                    .gap(px(SPACE_2))
                    .child(
                        Icon::new(LucideIcon::KeyRound)
                            .size(px(22.0))
                            .text_color(palette.text_faint),
                    )
                    .child(
                        div()
                            .text_size(palette.font_body())
                            .text_color(palette.text_muted)
                            .child(tr(
                                lang,
                                "No saved passwords or OTP items",
                                "没有已保存的密码或 OTP 条目",
                            )),
                    )
                    .child(
                        Button::new("credential-fill-manage")
                            .small()
                            .outline()
                            .label(tr(lang, "Manage credentials", "管理凭据"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss_modal(window, cx);
                                this.active_right_tool = Some(RightRailTool::Credentials);
                                cx.notify();
                            })),
                    ),
            );
        } else {
            body = body.child(
                div()
                    .text_size(palette.font_caption())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_secondary)
                    .child(tr(lang, "Credential candidates", "凭据候选项")),
            );
            let rows = choices
                .into_iter()
                .enumerate()
                .map(|(index, (source, label))| {
                    let active = selected == Some(source);
                    let ordinal = index + 1;
                    let (fill, ink) = if active {
                        (palette.accent_soft, palette.text_primary)
                    } else {
                        (transparent_black(), palette.text_secondary)
                    };
                    h_flex()
                        .id(("credential-fill-choice", index))
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(SPACE_2))
                        .px(px(SPACE_3))
                        .py(px(SPACE_2))
                        .bg(fill)
                        .cursor_pointer()
                        .hover(move |el| if active { el } else { el.bg(palette.hover) })
                        // Numbered candidate marker (`1`, `2`, …).
                        .child(
                            div()
                                .flex_shrink_0()
                                .size(px(18.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(palette.radius_badge())
                                .bg(if active {
                                    palette.accent
                                } else {
                                    palette.card_hover
                                })
                                .text_size(palette.font_caption())
                                .font_family(ui_mono_font())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if active {
                                    palette.accent_fg
                                } else {
                                    palette.text_muted
                                })
                                .child(ordinal.to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .truncate()
                                .text_size(palette.font_item())
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(ink)
                                .child(label),
                        )
                        .when(active, |el| el.child(kbd_cap("↵", false, &palette)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(ActiveModal::CredentialFill { selected, .. }) =
                                this.active_modal.as_mut()
                            {
                                *selected = Some(source);
                            }
                            cx.notify();
                        }))
                        .into_any_element()
                });
            let mut card = inset_group_card(&palette);
            let mut first = true;
            for row in rows {
                if !first {
                    card = card.child(inset_group_divider(&palette));
                }
                first = false;
                card = card.child(row);
            }
            body = body.child(card);
        }
        // Privacy assurance caption sits at the bottom of the sheet body.
        body = body.child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(SPACE_1))
                .child(
                    Icon::new(LucideIcon::ShieldCheck)
                        .size(px(13.0))
                        .flex_shrink_0()
                        .text_color(palette.success_fg),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(
                            lang,
                            "Sent only to this terminal. Never logged, never synced.",
                            "仅发送到当前终端，不会记录也不会同步。",
                        )),
                ),
        );
        let footer = h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(px(SPACE_2))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(palette.font_caption())
                    .text_color(palette.text_faint)
                    .child(if recording {
                        tr(lang, "Recording pauses during fill", "填充期间将暂停录制")
                    } else {
                        tr(
                            lang,
                            "Direct write · bypasses history",
                            "直接写入终端 · 不留历史",
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .child(
                        Button::new("credential-fill-cancel")
                            .small()
                            .ghost()
                            .label(tr(lang, "Ignore", "忽略"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.dismiss_modal(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("credential-fill-confirm")
                            .small()
                            .primary()
                            .disabled(selected.is_none())
                            .label(tr(lang, "Fill", "填充"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_credential_fill(window, cx)
                            })),
                    ),
            );
        modal_shell(
            "credential-fill-scroll",
            px(440.0),
            viewport,
            &palette,
            header,
            body,
            Some(footer.into_any_element()),
        )
        .into_any_element()
    }
}
