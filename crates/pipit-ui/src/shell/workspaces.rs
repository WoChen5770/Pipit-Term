use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::dock::{
    DockAreaState, DockPlacement, InsertTarget, PaneRef, PanelHandle, PanelId, PanelInfo,
    PanelState, register_panel,
};
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::*;
use pipit_core::{
    CoreError, CoreResult, ProtocolConfig, SessionId, SessionState, TerminalSize,
    TerminalTransport, TransportOutput, VaultStatus,
};
use pipit_ui_controls::Button;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::session_activity::{timestamp_ms, write_json_atomic};
use super::{ActiveModal, AppShell};
use crate::actions::ui_mono_font;
use crate::design_tokens::{SPACE_1, SPACE_2, SPACE_3, SPACE_4};
use crate::i18n::tr;
use crate::ui_kit::{
    ConfirmAction, ConfirmTone, inset_group_card, inset_group_divider, modal_header_title,
    modal_shell, small_input,
};
use crate::ui_theme::UiSemanticPalette;
use pipit_core::ResolvedLanguage;

fn localize_workspace_error(lang: ResolvedLanguage, error: &str) -> String {
    match error {
        "workspace data exceeds the supported size" => tr(
            lang,
            "Workspace data exceeds the supported size",
            "工作区数据超出支持的大小限制",
        )
        .into(),
        "unsupported workspace version" => {
            tr(lang, "Unsupported workspace version", "不支持的工作区版本").into()
        }
        "invalid saved workspace layout" => tr(
            lang,
            "Invalid saved workspace layout",
            "已保存的工作区布局无效",
        )
        .into(),
        other => other.to_owned(),
    }
}

const VERSION: u32 = 1;
const MAX_LAYOUT_FILE: u64 = 8 * 1024 * 1024;
const PANEL_NAME: &str = "SessionPanel";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum WorkspaceTarget {
    Host {
        profile: Uuid,
        label: Option<String>,
    },
    Local {
        program: String,
    },
    Empty,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedPane {
    key: Uuid,
    target: WorkspaceTarget,
}

pub(super) struct RestoredPane {
    template: Uuid,
    pane: SavedPane,
}

#[derive(Clone, Serialize, Deserialize)]
struct Template {
    id: Uuid,
    name: String,
    updated_ms: u64,
    layout: PanelState,
}

#[derive(Clone, Serialize, Deserialize)]
struct WorkspaceFile {
    version: u32,
    last: Option<Uuid>,
    templates: Vec<Template>,
}

pub(super) struct WorkspaceStore {
    path: PathBuf,
    file: WorkspaceFile,
    error: Option<String>,
    read_only: bool,
}

impl WorkspaceStore {
    pub(super) fn open(path: PathBuf) -> Self {
        let loaded = read_workspaces(&path);
        let error = loaded.as_ref().err().map(ToString::to_string);
        Self {
            path,
            read_only: error.is_some(),
            error,
            file: loaded.unwrap_or(WorkspaceFile {
                version: VERSION,
                last: None,
                templates: Vec::new(),
            }),
        }
    }

    fn save(&mut self, file: WorkspaceFile) -> bool {
        if self.read_only {
            return false;
        }
        match write_json_atomic(&self.path, &file) {
            Ok(()) => {
                self.file = file;
                self.error = None;
                true
            }
            Err(error) => {
                self.error = Some(error.to_string());
                false
            }
        }
    }
}

fn read_workspaces(path: &Path) -> io::Result<WorkspaceFile> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(WorkspaceFile {
                version: VERSION,
                last: None,
                templates: Vec::new(),
            });
        }
        Err(error) => return Err(error),
    };
    let mut contents = Vec::new();
    file.take(MAX_LAYOUT_FILE + 1).read_to_end(&mut contents)?;
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    if contents.len() as u64 > MAX_LAYOUT_FILE {
        return Err(invalid("workspace data exceeds the supported size"));
    }
    let parsed: WorkspaceFile = serde_json::from_slice(&contents)?;
    if parsed.version != VERSION {
        return Err(invalid("unsupported workspace version"));
    }
    let mut ids = HashSet::new();
    for template in &parsed.templates {
        if !ids.insert(template.id) || !validate_layout(&template.layout, &mut HashSet::new(), 0) {
            return Err(invalid("invalid saved workspace layout"));
        }
    }
    Ok(parsed)
}

fn validate_layout(node: &PanelState, keys: &mut HashSet<Uuid>, depth: usize) -> bool {
    if depth > 32 || keys.len() > 256 {
        return false;
    }
    match &node.info {
        PanelInfo::Panel(value) => {
            node.children.is_empty()
                && serde_json::from_value::<SavedPane>(value.clone())
                    .is_ok_and(|pane| keys.insert(pane.key))
        }
        PanelInfo::Tabs { active_index } => {
            (!node.children.is_empty() && *active_index < node.children.len())
                && node.children.iter().all(|leaf| {
                    matches!(leaf.info, PanelInfo::Panel(_))
                        && validate_layout(leaf, keys, depth + 1)
                })
        }
        PanelInfo::Stack { sizes, axis } => {
            *axis <= 1
                && (sizes.is_empty() || sizes.len() == node.children.len())
                && sizes.iter().all(|size| {
                    let size = f32::from(*size);
                    size.is_finite() && size >= 0.0
                })
                && node
                    .children
                    .iter()
                    .all(|child| validate_layout(child, keys, depth + 1))
        }
    }
}

fn for_each_pane(state: &mut PanelState, callback: &mut impl FnMut(&mut serde_json::Value)) {
    if let PanelInfo::Panel(value) = &mut state.info {
        callback(value);
    }
    for child in &mut state.children {
        for_each_pane(child, callback);
    }
}

fn layout_summary(state: &PanelState) -> (usize, usize, usize) {
    match &state.info {
        PanelInfo::Panel(value) => {
            let host = serde_json::from_value::<SavedPane>(value.clone())
                .is_ok_and(|pane| matches!(pane.target, WorkspaceTarget::Host { .. }));
            (1, 1, usize::from(host))
        }
        PanelInfo::Tabs { .. } => (
            1,
            1,
            state
                .children
                .iter()
                .map(|child| layout_summary(child).2)
                .sum(),
        ),
        PanelInfo::Stack { axis, .. } => state.children.iter().map(layout_summary).fold(
            (0, 0, 0),
            |(wide, high, hosts), (x, y, h)| {
                if *axis == 0 {
                    (wide + x, high.max(y), hosts + h)
                } else {
                    (wide.max(x), high + y, hosts + h)
                }
            },
        ),
    }
}

struct OfflinePane;

impl TerminalTransport for OfflinePane {
    fn write(&self, _: &[u8]) -> CoreResult<()> {
        Err(CoreError::TransportClosed)
    }
    fn resize(&self, _: TerminalSize) -> CoreResult<()> {
        Ok(())
    }
    fn take_output_rx(&self) -> Option<tokio::sync::mpsc::Receiver<TransportOutput>> {
        None
    }
    fn close(&self) -> CoreResult<()> {
        Ok(())
    }
    fn protocol_label(&self) -> &'static str {
        "Workspace"
    }
}

impl AppShell {
    #[allow(dead_code)]
    pub(super) fn restore_last_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(error) = self.workspaces.error.as_ref() {
            self.toast_message = Some(error.clone());
        } else if let Some(last) = self.workspaces.file.last {
            self.open_workspace_template(last, window, cx);
        }
    }

    fn open_workspace_template(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(template) = self
            .workspaces
            .file
            .templates
            .iter()
            .find(|template| template.id == id)
            .cloned()
        else {
            return;
        };
        let mut layout = template.layout;
        // Validation precedes any pane changes. Only saved targets and the split structure
        // are deserialized. Each restored panel gets a fresh process-free session ID.
        if !validate_layout(&layout, &mut HashSet::new(), 0) {
            return;
        }
        for session in self.registry.list() {
            self.close_session_tab(session.id, window, cx);
        }
        let mut bindings = HashMap::new();
        let mut restored_sessions = Vec::new();
        for_each_pane(&mut layout, &mut |value| {
            let pane: SavedPane =
                serde_json::from_value(value.clone()).expect("validated workspace pane");
            let title = self.workspace_pane_title(&pane.target);
            let session = self
                .mount_terminal_in_state(
                    title,
                    None,
                    None,
                    Arc::new(OfflinePane),
                    SessionState::Disconnected { reason: None },
                    TerminalSize::default(),
                    None,
                    window,
                    cx,
                )
                .expect("new workspace session ID");
            let panel = self.panels.get(&session).expect("new workspace panel");
            bindings.insert(session, panel.downgrade());
            restored_sessions.push(session);
            self.workspace_panes
                .insert(session, RestoredPane { template: id, pane });
            *value = serde_json::to_value(session).expect("session UUID");
        });
        register_panel(cx, PANEL_NAME, move |build, _, _| {
            let PanelInfo::Panel(value) = build.info() else {
                unreachable!("validated leaf")
            };
            let session = serde_json::from_value::<SessionId>(value.clone())
                .expect("validated session binding");
            let panel = bindings
                .get(&session)
                .and_then(WeakEntity::upgrade)
                .expect("mounted workspace panel");
            Arc::new(PanelHandle::new(panel))
        });
        let restored = DockAreaState {
            center: layout,
            ..Default::default()
        };
        let workspace_dock = self.create_dock_area(window, cx);
        let result = workspace_dock.update(cx, |dock, cx| dock.load(restored, window, cx));
        if let Err(error) = result {
            for session in restored_sessions {
                self.close_session_tab(session, window, cx);
            }
            self.toast_message = Some(error.to_string());
            self.focus_hosts_home(window, cx);
            return;
        }
        self.clear_session_tabs();
        if let Some(&first) = restored_sessions.first() {
            let active = self
                .active_session
                .filter(|sid| restored_sessions.contains(sid))
                .unwrap_or(first);
            self.push_session_tab(super::SessionTab {
                id: first,
                dock_area: workspace_dock.clone(),
                sessions: restored_sessions,
                active_session: active,
            });
        }
        self.dock_area = workspace_dock;
        self.sync_pane_focus_states(cx);
        let mut next = self.workspaces.file.clone();
        next.last = Some(id);
        if self.workspaces.file.last != next.last {
            self.workspaces.save(next);
        }
        self.focus_workspace(window, cx);
    }

    fn workspace_pane_title(&self, target: &WorkspaceTarget) -> String {
        let lang = self.lang();
        match target {
            WorkspaceTarget::Host { profile, label } => self
                .vault
                .get_host(*profile)
                .ok()
                .map(|host| host.name)
                .or_else(|| label.clone())
                .unwrap_or_else(|| format!("{} {profile}", tr(lang, "Saved host", "已保存主机"))),
            WorkspaceTarget::Local { .. } => tr(lang, "Local Shell", "本地 Shell").into(),
            WorkspaceTarget::Empty => tr(lang, "Empty Pane", "空窗格").into(),
        }
    }

    fn workspace_has_ready_target(&self, id: SessionId) -> bool {
        let Some(pane) = self.workspace_panes.get(&id) else {
            return false;
        };
        if self
            .registry
            .get(id)
            .is_none_or(|session| session.metadata().state == SessionState::Connecting)
        {
            return false;
        }
        match &pane.pane.target {
            WorkspaceTarget::Local { .. } => true,
            WorkspaceTarget::Host { profile, .. } => self
                .vault
                .get_host(*profile)
                .is_ok_and(|host| !matches!(host.protocol, ProtocolConfig::Mosh(_))),
            WorkspaceTarget::Empty => false,
        }
    }

    pub(super) fn connect_workspace_pane(
        &mut self,
        id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.workspace_panes.get(&id) else {
            return;
        };
        let target = pane.pane.target.clone();
        if !self.workspace_has_ready_target(id) {
            self.select_session_tab(id, window, cx);
            if matches!(target, WorkspaceTarget::Host { .. }) && !self.workspace_ui_unlocked() {
                self.open_vault_modal(window, cx);
            }
            return;
        }
        self.select_session_tab(id, window, cx);
        match target {
            WorkspaceTarget::Local { program } => {
                self.spawn_local_program_tab(&program, None, window, cx);
                if let Some(connected) = self.active_session.filter(|session| *session != id) {
                    self.place_restored_session(id, connected, window, cx);
                }
            }
            WorkspaceTarget::Host { profile, .. } => {
                if let Ok(host) = self.vault.get_host(profile) {
                    self.launch_saved_host_at(&host, false, Some(id), window, cx);
                }
            }
            WorkspaceTarget::Empty => {}
        }
    }

    pub(super) fn place_restored_session(
        &mut self,
        slot: SessionId,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot_tab_ix = self.tab_index_for_session(slot);
        let target_dock = slot_tab_ix
            .map(|ix| self.session_tabs[ix].dock_area.clone())
            .unwrap_or_else(|| self.dock_area.clone());
        let reassigned = match (self.panels.get(&slot), self.panels.get(&session).cloned()) {
            (Some(old), Some(new_panel)) => {
                let old = PanelId::from(old.entity_id());
                let new_id = PanelId::from(new_panel.entity_id());
                let session_tab_ix = self.tab_index_for_session(session);
                if session_tab_ix != slot_tab_ix {
                    if let Some(ix) = session_tab_ix {
                        self.session_tabs[ix].sessions.retain(|sid| *sid != session);
                        if self.session_tabs[ix].sessions.is_empty() {
                            self.remove_session_tab_at(ix);
                        }
                    }
                    let handle = Arc::new(PanelHandle::new(new_panel));
                    target_dock.update(cx, |dock, cx| {
                        dock.add_panel_view(handle, DockPlacement::Center, None, window, cx);
                    });
                }
                target_dock.update(cx, |dock, cx| {
                    let Some(tree) = dock.layout(DockPlacement::Center) else {
                        return false;
                    };
                    let Some(node) = tree.find_panel_node(old) else {
                        return false;
                    };
                    let Some(PaneRef::Tabs { panels, .. }) =
                        tree.find_node(node).map(|node| node.kind())
                    else {
                        return false;
                    };
                    let ix = panels.iter().position(|panel| *panel == old);
                    dock.move_panel(
                        new_id,
                        InsertTarget::Tabs {
                            node,
                            ix,
                            activate: true,
                        },
                        window,
                        cx,
                    );
                    true
                })
            }
            _ => false,
        };
        if reassigned {
            if let Some(ix) = self.tab_index_for_session(slot) {
                if !self.session_tabs[ix].sessions.contains(&session) {
                    self.session_tabs[ix].sessions.push(session);
                }
                self.session_tabs[ix].active_session = session;
            }
            self.close_session_tab(slot, window, cx);
            self.select_session_tab(session, window, cx);
        } else {
            self.close_session_tab(session, window, cx);
        }
    }

    pub(super) fn render_workspaces_status(
        &self,
        id: SessionId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pane = self.workspace_panes.get(&id)?;
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let (message, repair, banner_bg, banner_fg, dot_color) = match &pane.pane.target {
            WorkspaceTarget::Local { .. } => (
                tr(lang, "Local shell ready to start", "本地 Shell 待启动"),
                false,
                palette.info_bg,
                palette.info_fg,
                palette.info_dot,
            ),
            WorkspaceTarget::Empty => (
                tr(
                    lang,
                    "Choose a saved host for this pane",
                    "为此窗格选择已保存主机",
                ),
                true,
                palette.warning_bg,
                palette.warning_fg,
                palette.warning_dot,
            ),
            WorkspaceTarget::Host { .. } if !self.workspace_ui_unlocked() => (
                if self.vault.status() == VaultStatus::Uninitialized {
                    tr(lang, "Set a Master Password to connect", "设置主密码后连接")
                } else {
                    tr(lang, "Unlock the workspace to connect", "解锁工作台后连接")
                },
                false,
                palette.warning_bg,
                palette.warning_fg,
                palette.warning_dot,
            ),
            WorkspaceTarget::Host { profile, .. } => match self.vault.get_host(*profile) {
                Ok(host) if matches!(host.protocol, ProtocolConfig::Mosh(_)) => (
                    tr(
                        lang,
                        "This Mosh target needs a supported replacement",
                        "此 Mosh 目标需要替换为受支持的协议",
                    ),
                    true,
                    palette.warning_bg,
                    palette.warning_fg,
                    palette.warning_dot,
                ),
                Ok(_) => (
                    tr(lang, "Offline · ready to connect", "离线 · 可连接"),
                    false,
                    palette.info_bg,
                    palette.info_fg,
                    palette.info_dot,
                ),
                Err(_) => (
                    tr(lang, "Saved host is missing", "已引用的主机不存在"),
                    true,
                    palette.danger_bg,
                    palette.danger_fg,
                    palette.danger_dot,
                ),
            },
        };
        let busy = self
            .registry
            .get(id)
            .is_some_and(|session| session.metadata().state == SessionState::Connecting);
        let mut banner = h_flex()
            .items_center()
            .gap(px(SPACE_2))
            .px(px(SPACE_3))
            .py(px(SPACE_1))
            .flex_wrap()
            .bg(if busy { palette.info_bg } else { banner_bg })
            .border_b_1()
            .border_color(if busy {
                palette.info_fg.opacity(0.24)
            } else {
                banner_fg.opacity(0.24)
            })
            .text_size(palette.font_caption())
            .text_color(if busy { palette.info_fg } else { banner_fg })
            .child(
                div()
                    .flex_shrink_0()
                    .size(px(6.0))
                    .rounded(palette.radius_pill())
                    .bg(if busy { palette.info_dot } else { dot_color }),
            )
            .child(if busy {
                tr(lang, "Connecting…", "正在连接…")
            } else {
                message
            });
        if repair && self.vault.status() == VaultStatus::Unlocked {
            banner = banner.child(
                Button::new("workspace-repair")
                    .outline()
                    .xsmall()
                    .icon(Icon::new(LucideIcon::Wrench).xsmall())
                    .label(tr(lang, "Repair Reference", "修复引用"))
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.active_modal = Some(ActiveModal::RepairWorkspacePane(id));
                        cx.notify();
                    })),
            );
        }
        Some(banner.into_any_element())
    }

    pub(super) fn render_workspaces(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let mut body = v_flex()
            .gap(px(SPACE_2))
            .text_size(palette.font_item())
            .child(
                Button::new("workspace-save")
                    .outline()
                    .xsmall()
                    .icon(Icon::new(LucideIcon::Plus).xsmall())
                    .label(tr(lang, "Save Current Workspace", "保存布局"))
                    .disabled(self.workspaces.read_only || self.panels.is_empty())
                    .on_click(cx.listener(|shell, _, window, cx| {
                        shell.prompt_workspace_name(None, window, cx)
                    })),
            )
            .child(
                Button::new("workspace-connect-all")
                    .outline()
                    .xsmall()
                    .icon(Icon::new(LucideIcon::Plug).xsmall())
                    .label(tr(lang, "Connect All Ready Targets", "连接就绪"))
                    .disabled(
                        !self
                            .workspace_panes
                            .keys()
                            .any(|id| self.workspace_has_ready_target(*id)),
                    )
                    .on_click(cx.listener(|shell, _, window, cx| {
                        let ids: Vec<_> = shell
                            .ordered_sessions(cx)
                            .into_iter()
                            .map(|metadata| metadata.id)
                            .filter(|id| shell.workspace_has_ready_target(*id))
                            .collect();
                        for id in ids {
                            shell.connect_workspace_pane(id, window, cx);
                        }
                    })),
            );
        if let Some(error) = &self.workspaces.error {
            body = body
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(SPACE_2))
                        .px(px(SPACE_2))
                        .py(px(SPACE_1))
                        .rounded(palette.radius_control())
                        .bg(palette.danger_bg)
                        .border_1()
                        .border_color(palette.danger_fg.opacity(0.24))
                        .text_size(palette.font_caption())
                        .text_color(palette.danger_fg)
                        .child(Icon::new(LucideIcon::CircleAlert).xsmall())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(localize_workspace_error(lang, error)),
                        ),
                )
                .child(
                    Button::new("workspace-return-home")
                        .ghost()
                        .xsmall()
                        .label(tr(lang, "Return to Hosts", "返回主机"))
                        .on_click(
                            cx.listener(|shell, _, window, cx| shell.focus_hosts_home(window, cx)),
                        ),
                );
        }
        if self.workspaces.file.templates.is_empty() {
            body = body.child(
                v_flex()
                    .items_center()
                    .justify_center()
                    .gap(px(SPACE_1))
                    .py(px(SPACE_4))
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(
                        Icon::new(LucideIcon::LayoutGrid)
                            .small()
                            .text_color(palette.text_faint),
                    )
                    .child(tr(lang, "No saved workspaces.", "没有保存的工作区。")),
            );
        } else {
            let mut list_card = inset_group_card(&palette);
            for (idx, template) in self.workspaces.file.templates.iter().enumerate() {
                if idx > 0 {
                    list_card = list_card.child(inset_group_divider(&palette));
                }
                let id = template.id;
                let (columns, rows, hosts) = layout_summary(&template.layout);
                let hosts_label = if hosts == 1 {
                    tr(lang, "host", "台主机")
                } else {
                    tr(lang, "hosts", "台主机")
                };
                let updated = chrono::DateTime::from_timestamp_millis(
                    template.updated_ms.try_into().unwrap_or(i64::MAX),
                )
                .map(|time| {
                    time.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_default();
                let name = template.name.clone();
                list_card = list_card.child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(SPACE_1))
                        .p(px(SPACE_2))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .gap(px(SPACE_2))
                                .child(
                                    Icon::new(LucideIcon::LayoutGrid)
                                        .xsmall()
                                        .text_color(palette.accent_ink(palette.card)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "workspace-open-{id}"
                                            )))
                                            .w_full()
                                            .outline()
                                            .xsmall()
                                            .label(name)
                                            .on_click(cx.listener(move |shell, _, window, cx| {
                                                shell.confirm_open_workspace(id, window, cx)
                                            })),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .justify_between()
                                .gap(px(SPACE_2))
                                .text_size(palette.font_caption())
                                .text_color(palette.text_muted)
                                .child(div().child(format!("{columns}×{rows} · {hosts} {hosts_label}")))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(ui_mono_font())
                                        .text_size(palette.font_micro())
                                        .child(updated),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap(px(SPACE_1))
                                .flex_wrap()
                                .items_center()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "workspace-rename-{id}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::Pencil).xsmall())
                                    .label(tr(lang, "Rename", "重命名"))
                                    .on_click(cx.listener(move |shell, _, window, cx| {
                                        shell.prompt_workspace_name(Some(id), window, cx)
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "workspace-copy-{id}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::Copy).xsmall())
                                    .label(tr(lang, "Duplicate", "复制"))
                                    .on_click(cx.listener(move |shell, _, _, cx| {
                                        let mut next = shell.workspaces.file.clone();
                                        if let Some(mut copy) = next
                                            .templates
                                            .iter()
                                            .find(|template| template.id == id)
                                            .cloned()
                                        {
                                            copy.id = Uuid::new_v4();
                                            copy.name = format!(
                                                "{}{}",
                                                copy.name,
                                                tr(lang, " (Copy)", "（副本）")
                                            );
                                            copy.updated_ms = timestamp_ms();
                                            next.templates.push(copy);
                                            shell.workspaces.save(next);
                                            cx.notify();
                                        }
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "workspace-delete-{id}"
                                    )))
                                    .danger()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::Trash).xsmall())
                                    .label(tr(lang, "Delete", "删除"))
                                    .on_click(cx.listener(move |shell, _, _, cx| {
                                        let answer = shell.request_confirmation(
                                            ConfirmAction::new(
                                                tr(
                                                    lang,
                                                    "Delete this saved workspace?",
                                                    "删除此工作区模板？",
                                                ),
                                                tr(lang, "Delete", "删除"),
                                                ConfirmTone::Danger,
                                            )
                                            .message(tr(
                                                lang,
                                                "This deletes the saved template only. Hosts and credentials are not affected.",
                                                "仅删除保存的模板，主机和凭据不会受到影响。",
                                            )),
                                            cx,
                                        );
                                        cx.spawn(async move |shell, cx| {
                                            if answer.await.ok() == Some(true) {
                                                let _ = shell.update(cx, |shell, cx| {
                                                    let mut next = shell.workspaces.file.clone();
                                                    next.templates.retain(|entry| entry.id != id);
                                                    if next.last == Some(id) {
                                                        next.last = None;
                                                    }
                                                    shell.workspaces.save(next);
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                                ),
                        ),
                );
            }
            body = body.child(list_card);
        }
        body
    }

    fn confirm_open_workspace(&mut self, id: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .registry
            .list()
            .iter()
            .all(|session| !session.state.is_active())
        {
            self.open_workspace_template(id, window, cx);
            return;
        }
        let lang = self.lang();
        let answer = self.request_confirmation(
            ConfirmAction::new(
                tr(lang, "Open the saved workspace?", "打开保存的工作区？"),
                tr(lang, "Open Workspace", "打开布局"),
                ConfirmTone::Warning,
            )
            .message(tr(
                lang,
                "This closes the existing sessions in this window.",
                "这会关闭当前窗口中的现有会话。",
            )),
            cx,
        );
        cx.spawn_in(window, async move |shell, cx| {
            if answer.await.ok() == Some(true) {
                let _ = shell.update_in(cx, |shell, window, cx| {
                    shell.open_workspace_template(id, window, cx)
                });
            }
        })
        .detach();
    }

    fn prompt_workspace_name(
        &mut self,
        existing: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let old = existing
            .and_then(|id| {
                self.workspaces
                    .file
                    .templates
                    .iter()
                    .find(|entry| entry.id == id)
            })
            .map(|entry| entry.name.clone())
            .unwrap_or_default();
        let lang = self.lang();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(old)
                .placeholder(tr(lang, "Workspace name", "工作区名称"))
        });
        window.focus(&input.focus_handle(cx), cx);
        self.active_modal = Some(ActiveModal::WorkspaceName { existing, input });
        cx.notify();
    }

    fn save_workspace_name(
        &mut self,
        existing: Option<Uuid>,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = input
            .read(cx)
            .value()
            .trim()
            .chars()
            .filter(|ch| !ch.is_control())
            .take(100)
            .collect::<String>();
        if name.is_empty() {
            return;
        }
        let mut next = self.workspaces.file.clone();
        if let Some(id) = existing {
            if let Some(template) = next.templates.iter_mut().find(|template| template.id == id) {
                template.name = name;
                template.updated_ms = timestamp_ms();
            }
        } else if let Some(layout) = self.capture_workspace(cx) {
            let id = Uuid::new_v4();
            next.templates.push(Template {
                id,
                name,
                updated_ms: timestamp_ms(),
                layout,
            });
            next.last = Some(id);
        } else {
            return;
        }
        if self.workspaces.save(next) {
            self.dismiss_modal(window, cx);
        } else {
            let lang = self.lang();
            self.toast_message = self
                .workspaces
                .error
                .as_deref()
                .map(|e| localize_workspace_error(lang, e));
            cx.notify();
        }
    }

    pub(super) fn render_workspace_name(
        &self,
        existing: Option<Uuid>,
        input: &Entity<InputState>,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let input_for_save = input.clone();
        let input_for_enter = input.clone();
        let is_empty = input.read(cx).value().trim().is_empty();
        let header = modal_header_title(
            if existing.is_some() {
                tr(lang, "Rename Workspace", "重命名工作区")
            } else {
                tr(lang, "Save Workspace", "保存工作区")
            },
            &palette,
        );
        let body = div()
            .w_full()
            .on_key_down(cx.listener(move |shell, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter" {
                    shell.save_workspace_name(existing, &input_for_enter, window, cx);
                }
            }))
            .child(small_input(input));
        let footer = h_flex()
            .justify_end()
            .gap(px(SPACE_2))
            .child(
                Button::new("workspace-name-cancel")
                    .ghost()
                    .small()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|shell, _, window, cx| shell.dismiss_modal(window, cx))),
            )
            .child(
                Button::new("workspace-name-save")
                    .primary()
                    .small()
                    .disabled(is_empty)
                    .label(tr(lang, "Save", "保存"))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.save_workspace_name(existing, &input_for_save, window, cx);
                    })),
            );
        modal_shell(
            "workspace-name",
            px(400.0),
            viewport,
            &palette,
            header,
            body,
            Some(footer.into_any_element()),
        )
        .into_any_element()
    }

    fn capture_workspace(&self, cx: &App) -> Option<PanelState> {
        let mut layout = self.dock_area.read(cx).dump(cx).center;
        let mut count = 0;
        for_each_pane(&mut layout, &mut |value| {
            count += 1;
            let target = serde_json::from_value::<SessionId>(value.clone())
                .ok()
                .and_then(|session| {
                    if let Some(restored) = self.workspace_panes.get(&session) {
                        return Some(restored.pane.target.clone());
                    }
                    let live = self.registry.get(session)?;
                    if let Some(profile) = live
                        .metadata()
                        .destination
                        .and_then(|target| target.host_profile_id)
                    {
                        let label = self.vault.get_host(profile).ok().map(|host| host.name);
                        return Some(WorkspaceTarget::Host { profile, label });
                    }
                    live.transport()?
                        .local_shell_program()
                        .map(|program| WorkspaceTarget::Local {
                            program: program.to_owned(),
                        })
                })
                .unwrap_or(WorkspaceTarget::Empty);
            *value = serde_json::to_value(SavedPane {
                key: Uuid::new_v4(),
                target,
            })
            .expect("portable workspace target");
        });
        (count > 0 && validate_layout(&layout, &mut HashSet::new(), 0)).then_some(layout)
    }

    pub(super) fn render_workspace_repair(
        &self,
        id: SessionId,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let header = modal_header_title(
            tr(lang, "Repair Saved Host Reference", "修复已保存的主机引用"),
            &palette,
        );
        let candidates: Vec<_> = self
            .vault
            .list_hosts()
            .unwrap_or_default()
            .into_iter()
            .filter(|host| !matches!(host.protocol, ProtocolConfig::Mosh(_)))
            .collect();
        let mut body = v_flex().gap(px(SPACE_1));
        if candidates.is_empty() {
            body = body.child(
                v_flex()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap(px(SPACE_2))
                    .py(px(SPACE_4))
                    .text_size(palette.font_item())
                    .text_color(palette.text_muted)
                    .child(
                        Icon::new(LucideIcon::Server)
                            .small()
                            .text_color(palette.text_faint),
                    )
                    .child(tr(
                        lang,
                        "No compatible saved hosts available.",
                        "暂无可用的已保存主机。",
                    )),
            );
        } else {
            for host in candidates {
                let profile = host.meta.id;
                let title = format!("{} · {}", host.name, host.connection_address());
                body = body.child(
                    Button::new(SharedString::from(format!("repair-workspace-{profile}")))
                        .w_full()
                        .outline()
                        .small()
                        .label(title)
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            if let Ok(host) = shell.vault.get_host(profile) {
                                shell.update_workspace_reference(
                                    id,
                                    WorkspaceTarget::Host {
                                        profile,
                                        label: Some(host.name),
                                    },
                                    window,
                                    cx,
                                );
                            }
                        })),
                );
            }
        }
        let footer = h_flex()
            .justify_end()
            .gap(px(SPACE_2))
            .child(
                Button::new("workspace-repair-cancel")
                    .ghost()
                    .small()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|shell, _, window, cx| shell.dismiss_modal(window, cx))),
            )
            .child(
                Button::new("remove-workspace-reference")
                    .danger()
                    .small()
                    .label(tr(lang, "Remove Reference", "移除引用"))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.update_workspace_reference(id, WorkspaceTarget::Empty, window, cx)
                    })),
            );
        modal_shell(
            "workspace-repair",
            px(510.0),
            viewport,
            &palette,
            header,
            body,
            Some(footer.into_any_element()),
        )
        .into_any_element()
    }

    fn update_workspace_reference(
        &mut self,
        id: SessionId,
        target: WorkspaceTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(restored) = self.workspace_panes.get(&id) else {
            return;
        };
        let mut next = self.workspaces.file.clone();
        if let Some(template) = next
            .templates
            .iter_mut()
            .find(|template| template.id == restored.template)
        {
            let key = restored.pane.key;
            for_each_pane(&mut template.layout, &mut |value| {
                if let Ok(mut pane) = serde_json::from_value::<SavedPane>(value.clone())
                    && pane.key == key
                {
                    pane.target = target.clone();
                    *value = serde_json::to_value(pane).expect("workspace target");
                }
            });
            template.updated_ms = timestamp_ms();
            if !self.workspaces.save(next) {
                self.toast_message = self.workspaces.error.clone();
                cx.notify();
                return;
            }
        }
        let title = self.workspace_pane_title(&target);
        if let Some(restored) = self.workspace_panes.get_mut(&id) {
            restored.pane.target = target;
        }
        let _ = self
            .registry
            .update_metadata(id, |metadata| metadata.title = title);
        self.dismiss_modal(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::component::dock::{DockPlacement, PanelInfo, PanelState};
    use gpui_kit::{
        AppContext, KeyDownEvent, Keystroke, TestAppContext, VisualTestContext, WindowOptions, px,
        size,
    };
    use parking_lot::RwLock;
    use pipit_core::{SessionRegistry, SessionState, SettingsStore};
    use pipit_vault::VaultService;
    use uuid::Uuid;

    use super::{
        SavedPane, Template, VERSION, WorkspaceFile, WorkspaceStore, WorkspaceTarget,
        layout_summary, write_json_atomic,
    };
    use crate::AppShell;
    use crate::themes::ThemeRegistry;

    fn tab(pane: SavedPane) -> PanelState {
        PanelState {
            panel_name: "Tabs".into(),
            info: PanelInfo::Tabs { active_index: 0 },
            children: vec![PanelState {
                panel_name: super::PANEL_NAME.into(),
                info: PanelInfo::Panel(serde_json::to_value(pane).unwrap()),
                children: Vec::new(),
            }],
        }
    }

    #[gpui_kit::test]
    fn saved_adb_workspace_restores_offline_and_connects_in_the_original_slot(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.reduce_motion = true;
                settings.vault_security.workspace_lock_enabled = false;
            })
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture password").unwrap();
        let host = vault
            .save_host(pipit_core::HostProfile {
                meta: pipit_core::VaultRecordMeta::new(Uuid::nil()),
                name: "ADB phone".into(),
                group_id: None,
                tags: Vec::new(),
                notes: None,
                appearance: Default::default(),
                protocol: pipit_core::ProtocolConfig::Adb(
                    pipit_core::AdbConfig::parse("adb usb:fixture-device").unwrap(),
                ),
            })
            .unwrap();
        let template_id = Uuid::new_v4();
        let file = WorkspaceFile {
            version: VERSION,
            last: Some(template_id),
            templates: vec![Template {
                id: template_id,
                name: "ADB layout".into(),
                updated_ms: 0,
                layout: tab(SavedPane {
                    key: Uuid::new_v4(),
                    target: WorkspaceTarget::Host {
                        profile: host.meta.id,
                        label: Some(host.name.clone()),
                    },
                }),
            }],
        };
        write_json_atomic(&directory.path().join("workspaces.json"), &file).unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
                        vault,
                        settings,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.restore_last_workspace(window, cx);
                let placeholder = registry.list().pop().unwrap();
                assert_eq!(placeholder.protocol_label, "Workspace");
                assert!(matches!(
                    placeholder.state,
                    SessionState::Disconnected { .. }
                ));
                assert!(shell.adb_sessions.is_empty());
                shell.connect_workspace_pane(placeholder.id, window, cx);
                let sessions = registry.list();
                assert_eq!(sessions.len(), 1);
                assert_eq!(sessions[0].protocol_label, "ADB");
                assert_eq!(
                    sessions[0].destination_identity.as_deref(),
                    Some("USB:fixture-device")
                );
                assert_eq!(
                    sessions[0].destination.as_ref().unwrap().host_profile_id,
                    Some(host.meta.id)
                );
                assert!(matches!(sessions[0].state, SessionState::Connecting));
                assert!(registry.get(placeholder.id).is_none());
                let layout = shell.capture_workspace(cx).unwrap();
                assert_eq!(layout_summary(&layout), (1, 1, 1));
                shell.close_workspace_sessions();
            })
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn restores_saved_split_layout_on_request_without_opening_connections(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SettingsStore::open(dir.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&dir.path().join("vault.db")).unwrap());
        let restore_path = dir.path().join("workspaces.json");
        let template_id = Uuid::new_v4();
        let missing_host = Uuid::new_v4();
        let layout = PanelState {
            panel_name: "Stack".into(),
            info: PanelInfo::Stack {
                sizes: vec![px(300.), px(500.)],
                axis: 0,
            },
            children: vec![
                tab(SavedPane {
                    key: Uuid::new_v4(),
                    target: WorkspaceTarget::Host {
                        profile: missing_host,
                        label: Some("Fixture host".into()),
                    },
                }),
                tab(SavedPane {
                    key: Uuid::new_v4(),
                    target: WorkspaceTarget::Local {
                        program: "fixture-shell".into(),
                    },
                }),
            ],
        };
        let file = WorkspaceFile {
            version: VERSION,
            last: Some(template_id),
            templates: vec![Template {
                id: template_id,
                name: "QA layout".into(),
                updated_ms: 0,
                layout,
            }],
        };
        write_json_atomic(&restore_path, &file).unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
                        vault,
                        store,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        assert!(registry.list().is_empty());
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.restore_last_workspace(window, cx);
            });
        })
        .unwrap();
        cx.update(|cx| {
            let shell = shell.read(cx);
            assert_eq!(shell.workspace_panes.len(), 2);
            let entries = registry.list();
            assert_eq!(entries.len(), 2);
            assert!(entries.iter().all(|entry| {
                entry.protocol_label == "Workspace"
                    && matches!(entry.state, SessionState::Disconnected { .. })
            }));
            assert_eq!(
                shell
                    .dock_area
                    .read(cx)
                    .layout(DockPlacement::Center)
                    .unwrap()
                    .panels()
                    .count(),
                2
            );
            let captured = shell.capture_workspace(cx).unwrap();
            assert_eq!(layout_summary(&captured), (2, 1, 1));
            let json = serde_json::to_string(&captured).unwrap();
            assert!(json.contains(&missing_host.to_string()));
            assert!(json.contains("fixture-shell"));
            assert!(
                entries
                    .iter()
                    .all(|entry| !json.contains(&entry.id.to_string()))
            );
            assert!(!shell.workspace_has_ready_target(entries[0].id));
            assert!(shell.workspace_has_ready_target(entries[1].id));
        });
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                let ids: Vec<_> = shell
                    .ordered_sessions(cx)
                    .iter()
                    .map(|session| session.id)
                    .collect();
                for id in &ids {
                    let _ = registry.update_metadata(*id, |entry| entry.title = "Same name".into());
                }
                shell.select_session_tab(ids[1], window, cx);
                shell.focus_hosts_home(window, cx);
                assert!(shell.home_left_sidebar_open);
                shell.toggle_contextual_left_panel(cx);
                assert!(!shell.home_left_sidebar_open);
                shell.open_active_sftp(cx);
                assert!(!shell.home_left_sidebar_open);
                shell.focus_workspace(window, cx);
                assert_eq!(shell.active_session, Some(ids[1]));
                let first = KeyDownEvent {
                    keystroke: Keystroke::parse(if cfg!(target_os = "macos") {
                        "cmd-1"
                    } else {
                        "alt-1"
                    })
                    .unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                assert!(shell.handle_tab_number(&first, window, cx));
                assert_eq!(shell.active_session, Some(ids[0]));
                shell.close_session_tab(ids[1], window, cx);
                assert!(registry.get(ids[1]).is_none());
                assert!(registry.get(ids[0]).is_some());
            });
        })
        .unwrap();
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.simulate_resize(size(px(720.), px(480.)));
        cx.update_window(handle, |_, window, cx| {
            assert_eq!(window.viewport_size(), size(px(720.), px(480.)));
            let _ = window.draw(cx);
        })
        .unwrap();
        if cfg!(debug_assertions) {
            assert!(visual.debug_bounds("workspace-trailing-tools").is_none());
        }
    }

    #[test]
    fn newer_workspace_format_is_preserved_for_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspaces.json");
        let newer = br#"{"version":99,"last":null,"templates":[]}"#;
        std::fs::write(&path, newer).unwrap();
        let mut store = WorkspaceStore::open(path.clone());
        assert!(store.read_only);
        assert!(!store.save(store.file.clone()));
        assert_eq!(std::fs::read(path).unwrap(), newer);
    }
}
