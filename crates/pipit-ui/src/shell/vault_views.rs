use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Placement;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{AuthMethod, CredentialRecord, SecretText, VaultRecordMeta, VaultStatus};
use pipit_ui_controls::Button;
use uuid::Uuid;

use crate::actions::{shortcut_label, ui_mono_font};
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3, environment_colors};
use crate::i18n::tr;
use crate::settings_window::SettingsSection;
use crate::ui_kit::{
    ConfirmAction, ConfirmTone, StatusChip, env_badge, inset_group_card, inset_group_divider,
    segmented_option, segmented_shell, small_input, status_chip, surface_card, truncate_text,
};
use crate::ui_theme::UiSemanticPalette;

use super::drawers::RightRailTool;
use super::{ActiveModal, AppShell};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaletteCommand {
    NewLocalTab,
    SplitRight,
    SplitDown,
    QuickConnect,
    ToggleSftpDrawer,
    ToggleMonitorDrawer,
    ToggleContainersPage,
    ToggleProcessesPage,
    ToggleTunnelsDrawer,
    ToggleRecordingsDrawer,
    ToggleSessionsDrawer,
    ToggleAssistantDrawer,
    ToggleCommandJobsDrawer,
    ToggleNotesDrawer,
    ToggleSnippetsDrawer,
    ToggleCredentialsDrawer,
    ToggleRecording,
    ToggleBroadcast,
    CycleSidebarMode,
    ToggleAppearance,
    OpenPreferences,
    OpenPreferencesAppearance,
    OpenPreferencesSync,
    ToggleVaultLock,
}

impl PaletteCommand {
    pub const ALL: [(Self, &'static str, &'static str, &'static str); 24] = [
        (
            Self::ToggleSftpDrawer,
            "Open File Transfer",
            "打开文件传输",
            shortcut_label("⌘⇧S", "Ctrl+Shift+S"),
        ),
        (
            Self::ToggleMonitorDrawer,
            "Toggle Remote Host Monitor Drawer",
            "开关远程主机监控抽屉",
            "",
        ),
        (
            Self::ToggleContainersPage,
            "Toggle Containers and Compose",
            "开关容器与 Compose",
            "",
        ),
        (
            Self::ToggleProcessesPage,
            "Toggle Processes and Ports",
            "开关进程与端口",
            "",
        ),
        (
            Self::ToggleTunnelsDrawer,
            "Toggle Port Forwarding Tunnels Drawer",
            "开关端口转发隧道抽屉",
            "",
        ),
        (
            Self::ToggleRecordingsDrawer,
            "Toggle Session Recordings Drawer",
            "开关会话录像抽屉",
            "",
        ),
        (
            Self::ToggleSessionsDrawer,
            "Toggle Sessions and Connection Logs",
            "开关会话与连接日志",
            "",
        ),
        (
            Self::ToggleAssistantDrawer,
            "Toggle AI Assistant Drawer",
            "开关 AI 助手抽屉",
            "",
        ),
        (
            Self::ToggleCommandJobsDrawer,
            "Toggle MCP Tasks Drawer",
            "开关 MCP 任务抽屉",
            "",
        ),
        (
            Self::ToggleNotesDrawer,
            "Toggle Notes Drawer",
            "开关笔记抽屉",
            "",
        ),
        (
            Self::ToggleSnippetsDrawer,
            "Toggle Snippets Drawer",
            "开关快捷片段抽屉",
            shortcut_label("⌘⇧J", "Ctrl+Shift+J"),
        ),
        (
            Self::ToggleCredentialsDrawer,
            "Toggle Credentials & Keys Drawer",
            "开关密钥与凭据抽屉",
            "",
        ),
        (
            Self::ToggleRecording,
            "Start / Stop Session Recording",
            "开始 / 停止会话录像",
            shortcut_label("⌘⇧R", "Ctrl+Shift+R"),
        ),
        (
            Self::QuickConnect,
            "Quick Connect to Host…",
            "快速连接到主机…",
            shortcut_label("⌘K", "Ctrl+K"),
        ),
        (
            Self::NewLocalTab,
            "New Local Terminal Tab",
            "新建本地终端标签页",
            shortcut_label("⌘T", "Ctrl+T"),
        ),
        (
            Self::SplitRight,
            "Split Pane Horizontally (Right)",
            "向右水平分屏",
            shortcut_label("⌘D", "Ctrl+D"),
        ),
        (
            Self::SplitDown,
            "Split Pane Vertically (Down)",
            "向下垂直分屏",
            shortcut_label("⌘⇧D", "Ctrl+Shift+D"),
        ),
        (
            Self::ToggleBroadcast,
            "Toggle Multi-Pane Broadcast Input",
            "开关多窗格广播输入",
            shortcut_label("⌘⇧I", "Ctrl+Shift+I"),
        ),
        (
            Self::CycleSidebarMode,
            "Cycle Sidebar Mode (Expanded / Rail / Hidden)",
            "循环切换侧边栏模式（展开 / 导轨 / 隐藏）",
            shortcut_label("⌘B", "Ctrl+B"),
        ),
        (
            Self::ToggleAppearance,
            "Toggle Light / Dark Appearance",
            "切换浅色 / 深色外观",
            "",
        ),
        (
            Self::OpenPreferences,
            "Open Settings",
            "打开偏好设置",
            shortcut_label("⌘,", "Ctrl+,"),
        ),
        (
            Self::OpenPreferencesAppearance,
            "Settings: Appearance",
            "偏好设置：外观",
            "",
        ),
        (
            Self::OpenPreferencesSync,
            "Settings: Cloud Sync",
            "偏好设置：云同步",
            "",
        ),
        (
            Self::ToggleVaultLock,
            "Lock / Unlock Workspace",
            "锁定 / 解锁工作台",
            shortcut_label("⌘⇧L", "Ctrl+Shift+L"),
        ),
    ];
}

impl AppShell {
    pub(crate) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ensure_workspace_ui_access(window, cx) {
            return;
        }
        self.active_context_menu = None;
        let lang = self.lang();
        let query_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Type a command or snippet…",
                "输入命令或快捷片段搜索…",
            ))
        });
        let focus = query_input.focus_handle(cx);
        window.focus(&focus, cx);

        let sub = cx.subscribe_in(
            &query_input,
            window,
            |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => {
                    let q = input.read(cx).value().trim().to_lowercase();
                    if let Some((cmd, _, _, _)) =
                        PaletteCommand::ALL.iter().find(|(cmd, en, zh, _)| {
                            (*cmd != PaletteCommand::ToggleVaultLock
                                || this.workspace_lock_enabled())
                                && (q.is_empty()
                                    || en.to_lowercase().contains(&q)
                                    || zh.to_lowercase().contains(&q))
                        })
                    {
                        this.dismiss_modal(window, cx);
                        this.execute_palette_command(*cmd, window, cx);
                    } else if let Some(snippet) = this
                        .vault
                        .list_snippets()
                        .unwrap_or_default()
                        .into_iter()
                        .find(|s| {
                            s.name.to_lowercase().contains(&q)
                                || s.trigger
                                    .as_deref()
                                    .is_some_and(|t| t.to_lowercase().contains(&q))
                        })
                    {
                        this.dismiss_modal(window, cx);
                        this.show_snippets_library(cx);
                        this.select_snippet(snippet.meta.id, window, cx);
                    }
                }
                _ => {}
            },
        );

        self.active_modal = Some(ActiveModal::CommandPalette {
            query_input,
            _sub: sub,
        });
        cx.notify();
    }

    pub(crate) fn execute_palette_command(
        &mut self,
        cmd: PaletteCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            PaletteCommand::NewLocalTab => self.spawn_local_pty_tab(None, window, cx),
            PaletteCommand::SplitRight => self.split_active_session(Placement::Right, window, cx),
            PaletteCommand::SplitDown => self.split_active_session(Placement::Bottom, window, cx),
            PaletteCommand::QuickConnect => self.open_quick_connect(window, cx),
            PaletteCommand::ToggleSftpDrawer => self.open_remote_files(window, cx),
            PaletteCommand::ToggleMonitorDrawer => {
                self.toggle_right_tool(Some(RightRailTool::Monitor), cx)
            }
            PaletteCommand::ToggleContainersPage => {
                self.toggle_right_tool(Some(RightRailTool::Containers), cx)
            }
            PaletteCommand::ToggleProcessesPage => {
                self.toggle_right_tool(Some(RightRailTool::Processes), cx)
            }
            PaletteCommand::ToggleTunnelsDrawer => {
                self.toggle_right_tool(Some(RightRailTool::Tunnels), cx)
            }
            PaletteCommand::ToggleRecordingsDrawer => {
                self.toggle_right_tool(Some(RightRailTool::Recordings), cx)
            }
            PaletteCommand::ToggleSessionsDrawer => {
                self.toggle_right_tool(Some(RightRailTool::Sessions), cx)
            }
            PaletteCommand::ToggleAssistantDrawer => {
                let closing = self.is_right_tool_selected(RightRailTool::Assistant);
                self.toggle_right_tool(Some(RightRailTool::Assistant), cx);
                if !closing {
                    self.focus_ai_prompt(window, cx);
                }
            }
            PaletteCommand::ToggleCommandJobsDrawer => {
                self.toggle_right_tool(Some(RightRailTool::CommandJobs), cx)
            }
            PaletteCommand::ToggleNotesDrawer => {
                self.toggle_right_tool(Some(RightRailTool::Notes), cx)
            }
            PaletteCommand::ToggleSnippetsDrawer => {
                self.toggle_right_tool(Some(RightRailTool::Snippets), cx)
            }
            PaletteCommand::ToggleCredentialsDrawer => {
                self.toggle_right_tool(Some(RightRailTool::Credentials), cx)
            }
            PaletteCommand::ToggleRecording => self.toggle_active_recording(cx),
            PaletteCommand::ToggleBroadcast => self.toggle_broadcast_default(cx),
            PaletteCommand::CycleSidebarMode => self.cycle_sidebar_mode(cx),
            PaletteCommand::ToggleAppearance => self.toggle_appearance_mode(window, cx),
            PaletteCommand::OpenPreferences => {
                self.open_settings_tab(SettingsSection::General, window, cx)
            }
            PaletteCommand::OpenPreferencesAppearance => {
                self.open_settings_tab(SettingsSection::Appearance, window, cx)
            }
            PaletteCommand::OpenPreferencesSync => {
                self.open_settings_tab(SettingsSection::Cloud, window, cx)
            }
            PaletteCommand::ToggleVaultLock => self.open_vault_modal(window, cx),
        }
    }

    // -----------------------------------------------------------------------
    // Dedicated Sidebar Snippets View
    // -----------------------------------------------------------------------
    pub(crate) fn render_snippets_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.lang();
        v_flex().w_full().min_w_0().child(
            Button::new("open-snippets-library")
                .small()
                .outline()
                .label(tr(lang, "Snippets Library", "快捷片段"))
                .on_click(cx.listener(|this, _, _, cx| this.show_snippets_library(cx))),
        )
    }

    // -----------------------------------------------------------------------
    // Dedicated Sidebar Reusable Credentials View
    // -----------------------------------------------------------------------
    fn confirm_public_key_deployment(
        &mut self,
        credential: Uuid,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self
            .active_session
            .filter(|session| self.session_supports_sftp(*session))
        else {
            return;
        };
        let Some(connection) = self
            .session_drawers
            .get(&session)
            .and_then(|state| state.ssh_conn.clone())
        else {
            return;
        };
        let Some(destination) = self
            .registry
            .get(session)
            .and_then(|session| session.metadata().destination)
        else {
            return;
        };
        let Ok(name) = self
            .vault
            .with_credential(credential, |record| record.name.clone())
        else {
            return;
        };
        let lang = self.lang();
        let question = tr(
            lang,
            "Install this public key for the connected SSH account?",
            "为当前连接的 SSH 账号安装此公钥？",
        );
        let answer = self.request_confirmation(
            ConfirmAction::new(
                question,
                tr(lang, "Install Public Key", "安装公钥"),
                ConfirmTone::Primary,
            )
            .message(format!("{name} → {}", destination.address))
            .code("~/.ssh/authorized_keys"),
            cx,
        );
        let vault = self.vault.clone();
        let runtime = self.tokio_handle.clone();
        cx.spawn(async move |shell, cx| {
            if answer.await.ok() != Some(true) {
                return;
            }
            let work = runtime.spawn(async move {
                let auth = vault
                    .with_credential(credential, |record| record.auth.clone())
                    .map_err(|error| error.to_string())?;
                let public_key = tokio::task::spawn_blocking(move || {
                    pipit_transport::ssh_public_key_for_auth(&auth)
                })
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?;
                if vault.status() != VaultStatus::Unlocked {
                    return Err(tr(
                        lang,
                        "Workspace locked before deployment",
                        "部署前工作台已锁定",
                    )
                    .into());
                }
                let sftp = pipit_transport::SftpService::from_ssh(&connection)
                    .await
                    .map_err(|error| error.to_string())?;
                sftp.deploy_public_key(&public_key)
                    .await
                    .map_err(|error| error.to_string())
            });
            let status = match work.await {
                Ok(Ok(true)) => tr(lang, "Public key installed", "公钥已安装").to_owned(),
                Ok(Ok(false)) => {
                    tr(lang, "Public key was already installed", "公钥已经存在").to_owned()
                }
                Ok(Err(error)) => error,
                Err(error) => error.to_string(),
            };
            let _ = shell.update(cx, |shell, cx| {
                shell.toast_message = Some(status);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn render_credentials_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let muted = palette.text_muted;
        let border = palette.border_hairline;

        if !self.workspace_ui_unlocked() {
            let uninitialized = self.vault.status() == VaultStatus::Uninitialized;
            return v_flex()
                .w_full()
                .min_w_0()
                .gap(px(SPACE_2))
                .child(
                    surface_card(&palette)
                        .w_full()
                        .items_center()
                        .gap(px(SPACE_2))
                        .p(px(SPACE_3))
                        .child(
                            v_flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .size(px(52.0))
                                .rounded(palette.radius_card())
                                .bg(palette.accent_soft)
                                .child(
                                    Icon::new(if uninitialized {
                                        LucideIcon::KeyRound
                                    } else {
                                        LucideIcon::ShieldCheck
                                    })
                                    .size(px(22.0))
                                    .text_color(palette.accent_ink(palette.card.blend(palette.accent_soft))),
                                ),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .text_center()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(palette.font_item())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(if uninitialized {
                                            tr(lang, "Set Master Password", "设置主密码")
                                        } else {
                                            tr(lang, "Workspace locked", "工作台已锁定")
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(palette.font_caption())
                                        .text_color(muted)
                                        .child(if uninitialized {
                                            tr(
                                                lang,
                                                "Set a Master Password before saving reusable SSH credentials.",
                                                "设置主密码后才能保存可复用的 SSH 凭据。",
                                            )
                                        } else {
                                            tr(
                                                lang,
                                                "Unlock the workspace to use reusable SSH credentials.",
                                                "解锁工作台后即可使用可复用的 SSH 凭据。",
                                            )
                                        }),
                                ),
                        ),
                )
                .child(
                    Button::new("cred-unlock")
                        .primary()
                        .small()
                        .label(if uninitialized {
                            tr(lang, "Set Master Password", "设置密码")
                        } else {
                            tr(lang, "Unlock Workspace", "解锁")
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_vault_modal(window, cx);
                        })),
                );
        }

        let creds = self.vault.list_credentials().unwrap_or_default();

        let mut rows = inset_group_card(&palette).child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap(px(SPACE_2))
                .px(px(SPACE_3))
                .py(px(SPACE_2))
                .child(status_chip(
                    format!("{} {}", creds.len(), tr(lang, "items", "条目")),
                    StatusChip::Neutral,
                    &palette,
                )),
        );
        if creds.is_empty() {
            rows = rows.child(inset_group_divider(&palette)).child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(SPACE_2))
                    .p(px(SPACE_3))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(palette.text_muted)
                            .child(Icon::new(LucideIcon::KeyRound).size(px(14.0))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(palette.font_caption())
                            .text_color(muted)
                            .child(tr(lang, "No reusable credentials yet.", "暂无可复用凭据。")),
                    ),
            );
        }
        for cred_pos in 0..creds.len() {
            let cred = &creds[cred_pos];
            let cid = cred.meta.id;
            let can_deploy = self
                .contextual_session()
                .is_some_and(|session| self.session_supports_sftp(session))
                && matches!(
                    &cred.auth,
                    AuthMethod::PrivateKey { .. } | AuthMethod::PrivateKeyFile { .. }
                );
            let (kind_lbl, icon) = match &cred.auth {
                AuthMethod::Password { .. } => (tr(lang, "Password", "密码"), LucideIcon::Lock),
                AuthMethod::PrivateKeyFile { .. } => {
                    (tr(lang, "Key File", "密钥文件"), LucideIcon::FileText)
                }
                AuthMethod::PrivateKey { .. } => {
                    (tr(lang, "Inline Key", "内联密钥"), LucideIcon::KeyRound)
                }
                _ => (tr(lang, "Auth", "认证"), LucideIcon::ShieldCheck),
            };
            let secret_value = match &cred.auth {
                AuthMethod::Password { password } => password.expose().to_owned(),
                AuthMethod::PrivateKeyFile { path, .. } => path.clone(),
                AuthMethod::PrivateKey {
                    private_key_pem, ..
                } => private_key_pem.expose().to_owned(),
                _ => String::new(),
            };
            let copy_value = secret_value.clone();
            let cred_name = cred.name.clone();
            let linked_env = self.linked_env_labels(cid);
            let username = cred
                .username
                .clone()
                .unwrap_or_else(|| tr(lang, "(host user)", "(主机用户)").to_owned());
            rows = rows.child(inset_group_divider(&palette)).child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .px(px(SPACE_3))
                    .py(px(SPACE_2))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                v_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .size(px(32.0))
                                    .rounded(palette.radius_control())
                                    .bg(palette.accent_soft)
                                    .child(
                                        Icon::new(icon).size(px(16.0)).text_color(palette.accent_ink(palette.card.blend(palette.accent_soft))),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.0))
                                    .child(truncate_text(cred.name.clone()))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(SPACE_1))
                                            .child(status_chip(
                                                kind_lbl,
                                                StatusChip::Neutral,
                                                &palette,
                                            ))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .max_w_full()
                                                    .truncate()
                                                    .text_size(palette.font_micro())
                                                    .text_color(muted)
                                                    .child(username.clone()),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(SPACE_1))
                                    .when(can_deploy, |actions| {
                                        actions.child(
                                            Button::new(SharedString::from(format!(
                                                "sb-cred-deploy-{cid}"
                                            )))
                                            .ghost()
                                            .xsmall()
                                            .icon(LucideIcon::Upload)
                                            .tooltip(tr(
                                                lang,
                                                "Deploy Public Key to Active SSH Host",
                                                "部署公钥到当前 SSH 主机",
                                            ))
                                            .on_click(cx.listener(move |shell, _, window, cx| {
                                                shell
                                                    .confirm_public_key_deployment(cid, window, cx);
                                            })),
                                        )
                                    })
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "sb-cred-del-{cid}"
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Delete)
                                        .tooltip(tr(lang, "Delete credential", "删除凭据"))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                let lang = this.lang();
                                                let title = if lang.is_zh() {
                                                    format!("删除凭据「{cred_name}」？")
                                                } else {
                                                    format!("Delete credential \"{cred_name}\"?")
                                                };
                                                let detail = tr(
                                                    lang,
                                                    "Hosts referencing this credential will need to be updated.",
                                                    "引用此凭据的主机将需要重新配置认证方式。",
                                                );
                                                let answer = this.request_confirmation(
                                                    ConfirmAction::new(
                                                        title,
                                                        tr(lang, "Delete", "删除"),
                                                        ConfirmTone::Danger,
                                                    )
                                                    .message(detail),
                                                    cx,
                                                );
                                                cx.spawn(async move |shell, cx| {
                                                    if answer.await.ok() == Some(true) {
                                                        let _ = shell.update(cx, |this, cx| {
                                                            if let Err(err) = this.vault.delete_credential(cid) {
                                                                this.toast_message = Some(err.to_string());
                                                            }
                                                            cx.notify();
                                                        });
                                                    }
                                                })
                                                .detach();
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    // Masked secret row with copy + reveal triggers.
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_2))
                            .px(px(SPACE_2))
                            .py(px(SPACE_1))
                            .rounded(palette.radius_control())
                            .bg(palette.bg_4)
                            .border_1()
                            .border_color(border)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(palette.font_item())
                                    .font_family(ui_mono_font())
                                    .text_color(palette.text_secondary)
                                    .child(masked_dots(secret_value.chars().count())),
                            )
                            .child(
                                Button::new(SharedString::from(format!("sb-cred-copy-{cid}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Copy)
                                    .tooltip(tr(lang, "Copy credential", "复制凭据"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_value.clone(),
                                        ));
                                        this.toast_message = Some(
                                            tr(
                                                this.lang(),
                                                "Credential copied to clipboard",
                                                "凭据已复制到剪贴板",
                                            )
                                            .into(),
                                        );
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(!linked_env.is_empty(), |card| {
                        card.child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .flex_wrap()
                                .items_center()
                                .gap(px(SPACE_1))
                                .child(
                                    div()
                                        .text_size(palette.font_micro())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(muted)
                                        .child(tr(lang, "LINKED HOSTS", "关联主机")),
                                )
                                .children(
                                    linked_env.into_iter().map(|env| env_badge(&env, &palette)),
                                ),
                        )
                    }),
            );
        }

        let is_key = self.new_cred_is_key_file;
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_3))
            .child(rows)
            .child(
                surface_card(&palette)
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .p(px(SPACE_3))
                    .child(
                        div()
                            .text_size(palette.font_caption())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child(tr(lang, "NEW REUSABLE CREDENTIAL", "新建可复用凭据")),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .child(
                                div()
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_secondary)
                                    .child(tr(lang, "Name", "名称")),
                            )
                            .child(small_input(&self.cred_name_input)),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .child(
                                div()
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_secondary)
                                    .child(tr(lang, "Username · optional", "用户名 · 可选")),
                            )
                            .child(small_input(&self.cred_user_input)),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(SPACE_1))
                            .child(
                                div()
                                    .text_size(palette.font_caption())
                                    .text_color(palette.text_secondary)
                                    .child(if is_key {
                                        tr(lang, "Key file path", "密钥文件路径")
                                    } else {
                                        tr(lang, "Password", "密码")
                                    }),
                            )
                            .child(if is_key {
                                small_input(&self.cred_secret_input)
                            } else {
                                small_input(&self.cred_secret_input).mask_toggle()
                            }),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .justify_between()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                segmented_shell(&palette)
                                    .id("cred-kind-toggle")
                                    .child(
                                        segmented_option(
                                            "cred-kind-password",
                                            tr(lang, "Password", "密码"),
                                            !is_key,
                                            &palette,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                if this.new_cred_is_key_file {
                                                    this.new_cred_is_key_file = false;
                                                    this.cred_secret_input.update(cx, |s, cx| {
                                                        s.set_masked(true, window, cx);
                                                    });
                                                    cx.notify();
                                                }
                                            }),
                                        ),
                                    )
                                    .child(
                                        segmented_option(
                                            "cred-kind-key",
                                            tr(lang, "Key File", "密钥文件"),
                                            is_key,
                                            &palette,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                if !this.new_cred_is_key_file {
                                                    this.new_cred_is_key_file = true;
                                                    this.cred_secret_input.update(cx, |s, cx| {
                                                        s.set_masked(false, window, cx);
                                                    });
                                                    cx.notify();
                                                }
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                Button::new("cred-save-btn")
                                    .primary()
                                    .small()
                                    .label(tr(lang, "Save", "保存"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let name = this
                                            .cred_name_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        let user = this
                                            .cred_user_input
                                            .read(cx)
                                            .value()
                                            .trim()
                                            .to_string();
                                        let secret =
                                            this.cred_secret_input.read(cx).value().to_string();
                                        if name.is_empty() || secret.is_empty() {
                                            this.toast_message = Some(
                                                tr(
                                                    this.lang(),
                                                    "Enter a name and secret value.",
                                                    "请填写名称和凭据内容。",
                                                )
                                                .into(),
                                            );
                                            cx.notify();
                                            return;
                                        }
                                        let auth = if this.new_cred_is_key_file {
                                            AuthMethod::PrivateKeyFile {
                                                path: secret,
                                                passphrase: None,
                                            }
                                        } else {
                                            AuthMethod::Password {
                                                password: SecretText::new(secret),
                                            }
                                        };
                                        let rec = CredentialRecord {
                                            meta: VaultRecordMeta::new(Uuid::nil()),
                                            name,
                                            username: (!user.is_empty()).then_some(user),
                                            auth,
                                        };
                                        match this.vault.save_credential(rec) {
                                            Ok(_) => {
                                                this.cred_name_input.update(cx, |s, cx| {
                                                    s.set_value(String::new(), window, cx)
                                                });
                                                this.cred_user_input.update(cx, |s, cx| {
                                                    s.set_value(String::new(), window, cx)
                                                });
                                                this.cred_secret_input.update(cx, |s, cx| {
                                                    s.set_value(String::new(), window, cx)
                                                });
                                                this.toast_message = Some(
                                                    tr(
                                                        this.lang(),
                                                        "Credential saved",
                                                        "凭据已保存",
                                                    )
                                                    .into(),
                                                );
                                            }
                                            Err(err) => {
                                                this.toast_message = Some(err.to_string());
                                            }
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }

    /// Environment labels derived from the saved hosts linked to a specific credential.
    pub(crate) fn linked_env_labels(&self, credential_id: Uuid) -> Vec<String> {
        self.vault
            .list_hosts()
            .unwrap_or_default()
            .into_iter()
            .filter(|host| {
                host.try_ssh_config().is_some_and(|ssh| {
                    matches!(ssh.auth, AuthMethod::CredentialRef { credential_id: id } if id == credential_id)
                })
            })
            .flat_map(|host| host.tags)
            .filter(|tag| environment_colors(tag, false).is_some())
            .fold(Vec::new(), |mut acc, tag| {
                let tag = tag.trim().to_owned();
                if !acc.iter().any(|seen: &String| *seen == tag) {
                    acc.push(tag);
                }
                acc
            })
    }
}

/// Fixed-count masking that never leaks the real secret length.
fn masked_dots(_len: usize) -> SharedString {
    SharedString::from("••••••••••••")
}
