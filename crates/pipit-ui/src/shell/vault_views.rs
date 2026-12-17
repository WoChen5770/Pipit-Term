use gpui_kit::base::Placement;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{AuthMethod, CredentialRecord, SecretText, VaultRecordMeta, VaultStatus};
use uuid::Uuid;

use crate::actions::ui_mono_font;
use crate::design_tokens::{
    FONT_CAPTION_PX, FONT_ITEM_PX, FONT_MICRO_PX, SPACE_1, SPACE_2, SPACE_3,
};
use crate::i18n::tr;
use crate::settings_window::SettingsSection;
use crate::ui_kit::{
    StatusChip, env_badge, inset_group_card, inset_group_divider, small_input, status_chip,
    surface_card, truncate_text,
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
            "File Transfer Window",
            "文件传输窗口",
            "⌘⇧S",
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
            "Toggle MCP Approvals & Tasks Drawer",
            "开关 MCP 审批与后台任务抽屉",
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
            "开关代码片段抽屉",
            "⌘⇧J",
        ),
        (
            Self::ToggleCredentialsDrawer,
            "Toggle Credentials & Keys Drawer",
            "开关密钥与凭证抽屉",
            "",
        ),
        (
            Self::ToggleRecording,
            "Start / Stop Session Recording",
            "开始 / 停止会话录像",
            "⌘⇧R",
        ),
        (
            Self::QuickConnect,
            "Quick Connect to Host...",
            "快速连接到主机...",
            "⌘K",
        ),
        (
            Self::NewLocalTab,
            "New Local Terminal Tab",
            "新建本地终端标签页",
            "⌘T",
        ),
        (
            Self::SplitRight,
            "Split Pane Horizontally (Right)",
            "向右水平分屏",
            "⌘D",
        ),
        (
            Self::SplitDown,
            "Split Pane Vertically (Down)",
            "向下垂直分屏",
            "⌘⇧D",
        ),
        (
            Self::ToggleBroadcast,
            "Toggle Multi-Pane Broadcast Input",
            "开关多窗格广播输入",
            "⌘⇧I",
        ),
        (
            Self::CycleSidebarMode,
            "Cycle Sidebar Mode (Expanded / Rail / Hidden)",
            "循环切换侧边栏模式（展开 / 导轨 / 隐藏）",
            "⌘B",
        ),
        (
            Self::ToggleAppearance,
            "Toggle Light / Dark Appearance",
            "切换浅色 / 深色外观",
            "",
        ),
        (
            Self::OpenPreferences,
            "Open Preferences Window",
            "打开偏好设置窗口",
            "⌘,",
        ),
        (
            Self::OpenPreferencesAppearance,
            "Preferences: Appearance & Themes",
            "偏好设置：外观与主题",
            "",
        ),
        (
            Self::OpenPreferencesSync,
            "Preferences: WebDAV E2EE Sync",
            "偏好设置：WebDAV 端到端加密同步",
            "",
        ),
        (
            Self::ToggleVaultLock,
            "Lock / Unlock Workspace",
            "锁定 / 解锁工作台",
            "⌘⇧L",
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
                "Type a command or snippet...",
                "输入命令名称或快捷键搜索...",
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
                self.toggle_right_tool(Some(RightRailTool::Assistant), cx)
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
                .label(tr(lang, "Snippets Library", "快捷片段库"))
                .on_click(cx.listener(|this, _, _, cx| this.show_snippets_library(cx))),
        )
    }

    // -----------------------------------------------------------------------
    // Dedicated Sidebar Reusable Credentials View
    // -----------------------------------------------------------------------
    fn confirm_public_key_deployment(
        &mut self,
        credential: Uuid,
        window: &mut Window,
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
        let detail = format!("{name} → {}\n~/.ssh/authorized_keys", destination.address);
        let answer = window.prompt(
            PromptLevel::Warning,
            question,
            Some(&detail),
            &[
                tr(lang, "Cancel", "取消"),
                tr(lang, "Install Public Key", "安装公钥"),
            ],
            cx,
        );
        let vault = self.vault.clone();
        let runtime = self.tokio_handle.clone();
        cx.spawn(async move |shell, cx| {
            if answer.await.ok() != Some(1) {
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
                                    Icon::new(IconName::Asterisk)
                                        .size(px(22.0))
                                        .text_color(palette.accent),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(FONT_ITEM_PX))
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
                                        .text_size(px(FONT_CAPTION_PX))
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
                            tr(lang, "Set Master Password", "设置主密码")
                        } else {
                            tr(lang, "Unlock Workspace", "解锁工作台")
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_vault_modal(window, cx);
                        })),
                );
        }

        let creds = self.vault.list_credentials().unwrap_or_default();
        let passwords = creds
            .iter()
            .filter(|cred| matches!(cred.auth, AuthMethod::Password { .. }))
            .count();
        let keys = creds
            .iter()
            .filter(|cred| {
                matches!(
                    cred.auth,
                    AuthMethod::PrivateKey { .. } | AuthMethod::PrivateKeyFile { .. }
                )
            })
            .count();

        // Underlined category tabs (`All` / `Passwords` / `Keys` / `Certificates`).
        let categories: [(bool, &'static str, usize); 4] = [
            (true, tr(lang, "All", "全部"), creds.len()),
            (false, tr(lang, "Passwords", "密码"), passwords),
            (false, tr(lang, "Keys", "密钥"), keys),
            (false, tr(lang, "Certificates", "证书"), 0),
        ];
        let tabs =
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(SPACE_3))
                .border_b_1()
                .border_color(border)
                .children(categories.into_iter().enumerate().map(
                    |(index, (active, label, count))| {
                        v_flex()
                            .id(SharedString::from(format!("cred-tab-{index}")))
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(2.0))
                            .pb(px(SPACE_1))
                            .border_b_2()
                            .border_color(if active {
                                palette.accent
                            } else {
                                hsla(0.0, 0.0, 0.0, 0.0)
                            })
                            .text_size(px(FONT_CAPTION_PX))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if active { palette.text_primary } else { muted })
                            .child(
                                h_flex().items_center().gap(px(SPACE_1)).child(label).child(
                                    div()
                                        .text_size(px(FONT_MICRO_PX))
                                        .text_color(palette.text_faint)
                                        .child(format!("{count}")),
                                ),
                            )
                    },
                ));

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
                            .child(Icon::new(IconName::Asterisk).size(px(14.0))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(FONT_CAPTION_PX))
                            .text_color(muted)
                            .child(tr(lang, "No reusable credentials yet.", "暂无可复用凭证。")),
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
                AuthMethod::Password { .. } => (tr(lang, "Password", "密码"), IconName::Asterisk),
                AuthMethod::PrivateKeyFile { .. } => {
                    (tr(lang, "Key File", "密钥文件"), IconName::FileText)
                }
                AuthMethod::PrivateKey { .. } => {
                    (tr(lang, "Inline Key", "内联密钥"), IconName::Asterisk)
                }
                _ => (tr(lang, "Auth", "认证"), IconName::Asterisk),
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
                                    .size(px(52.0))
                                    .rounded(palette.radius_control())
                                    .bg(palette.accent_soft)
                                    .child(
                                        Icon::new(icon).size(px(20.0)).text_color(palette.accent),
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
                                            .items_center()
                                            .gap(px(SPACE_1))
                                            .child(status_chip(
                                                kind_lbl,
                                                StatusChip::Neutral,
                                                &palette,
                                            ))
                                            .child(status_chip(
                                                username.clone(),
                                                StatusChip::Neutral,
                                                &palette,
                                            )),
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
                                            .icon(IconName::ArrowUp)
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
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                let lang = this.lang();
                                                let title = if lang.is_zh() {
                                                    format!("删除凭证「{cred_name}」？")
                                                } else {
                                                    format!("Delete credential \"{cred_name}\"?")
                                                };
                                                let detail = tr(
                                                    lang,
                                                    "Hosts referencing this credential will need to be updated.",
                                                    "引用此凭证的主机将需要重新配置认证方式。",
                                                );
                                                let answer = window.prompt(
                                                    PromptLevel::Warning,
                                                    &title,
                                                    Some(detail),
                                                    &[
                                                        tr(lang, "Cancel", "取消"),
                                                        tr(lang, "Delete", "删除"),
                                                    ],
                                                    cx,
                                                );
                                                cx.spawn(async move |shell, cx| {
                                                    if answer.await.ok() == Some(1) {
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
                                    .text_size(px(FONT_ITEM_PX))
                                    .font_family(ui_mono_font())
                                    .text_color(palette.text_secondary)
                                    .child(masked_dots(secret_value.chars().count())),
                            )
                            .child(
                                Button::new(SharedString::from(format!("sb-cred-copy-{cid}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Copy)
                                    .tooltip(tr(lang, "Copy secret", "复制密钥"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_value.clone(),
                                        ));
                                        this.toast_message = Some(
                                            tr(this.lang(), "Credential copied to clipboard", "凭证已复制到剪贴板").into(),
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
                                        .text_size(px(FONT_MICRO_PX))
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
            .child(tabs)
            .child(rows)
            .child(
                surface_card(&palette)
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .p(px(SPACE_3))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(SPACE_1))
                            .child(
                                div()
                                    .text_size(px(FONT_CAPTION_PX))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(muted)
                                    .child(tr(lang, "NEW REUSABLE CREDENTIAL", "新建可复用凭证")),
                            )
                            .child(status_chip(
                                if is_key {
                                    tr(lang, "Key", "密钥")
                                } else {
                                    tr(lang, "Password", "密码")
                                },
                                if is_key {
                                    StatusChip::Accent
                                } else {
                                    StatusChip::Neutral
                                },
                                &palette,
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .child(small_input(&self.cred_name_input)),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .child(small_input(&self.cred_user_input)),
                    )
                    .child(div().w_full().min_w_0().child(if is_key {
                        small_input(&self.cred_secret_input)
                    } else {
                        small_input(&self.cred_secret_input).mask_toggle()
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .justify_between()
                            .items_center()
                            .gap(px(SPACE_2))
                            .child(
                                Button::new("cred-kind-toggle")
                                    .outline()
                                    .xsmall()
                                    .label(if is_key {
                                        tr(lang, "Key File", "密钥文件")
                                    } else {
                                        tr(lang, "Password", "密码")
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.new_cred_is_key_file = !this.new_cred_is_key_file;
                                        let masked = !this.new_cred_is_key_file;
                                        this.cred_secret_input.update(cx, |s, cx| {
                                            s.set_masked(masked, window, cx);
                                        });
                                        cx.notify();
                                    })),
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
                                        let _ = this.vault.save_credential(rec);
                                        this.cred_name_input.update(cx, |s, cx| {
                                            s.set_value(String::new(), window, cx)
                                        });
                                        this.cred_secret_input.update(cx, |s, cx| {
                                            s.set_value(String::new(), window, cx)
                                        });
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
            .filter(|tag| {
                matches!(
                    tag.trim().to_ascii_lowercase().as_str(),
                    "prod"
                        | "production"
                        | "staging"
                        | "stage"
                        | "dev"
                        | "development"
                        | "test"
                        | "lab"
                )
            })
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
