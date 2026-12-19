use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::{Disableable, Selectable};
use gpui_kit::component::button::ButtonVariants;
use pipit_ui_controls::Button;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::{SessionDestination, SessionId, SessionState, TerminalSize};
use pipit_remote_ops::{
    Accelerator, Availability, Container, ContainerAction, ContainerDetails, Engine, Inventory,
    ListeningPort, MonitorRegistry, MonitorTarget, Process, ProcessDetails, RemoteOps, Signal,
};
use pipit_transport::{SshConnectionHandle, SshTransport};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{ActiveModal, AppShell, drawers::RightRailTool};
use crate::design_tokens::{SPACE_1, SPACE_2};
use crate::i18n::tr;
use crate::ui_kit::{
    StatusChip, modal_header_title, modal_shell, segmented_option, segmented_shell, small_input,
    status_chip, strip_ansi_escapes, surface_card, truncate_text,
};
use crate::ui_theme::UiSemanticPalette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpsKind {
    Containers,
    Processes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessOrder {
    Cpu,
    Memory,
    Pid,
    Name,
}

struct Poll {
    key: Uuid,
    session: SessionId,
    kind: OpsKind,
    connection: SshConnectionHandle,
    interval: Duration,
    ports: bool,
    stop: CancellationToken,
}

impl Drop for Poll {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

enum Data {
    Containers(Availability, Inventory),
    Processes(Vec<Process>),
    Ports(Vec<ListeningPort>),
    Error(String),
}

enum Detail {
    Loading,
    Container(ContainerDetails),
    Process(Process, ProcessDetails),
    Logs(String),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ContainerGroupFilter {
    All,
    Project(String),
    Standalone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectionMode {
    Details,
    Logs,
}

#[derive(Clone)]
struct LogSession {
    engine: Engine,
    container_id: String,
    lines: usize,
    following: bool,
}

struct Selection {
    id: Uuid,
    title: String,
    container_id: Option<String>,
    mode: SelectionMode,
    detail: Detail,
    reveal_environment: bool,
    stop: CancellationToken,
    logs: Option<LogSession>,
    logs_scroll: ScrollHandle,
}

impl Drop for Selection {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

struct Action {
    title: String,
    target: String,
    session: SessionId,
    connection: SshConnectionHandle,
    kind: ActionKind,
}

#[derive(Clone)]
enum ActionKind {
    Container(Engine, Option<String>, ContainerAction),
    Signal(Process, ProcessDetails, Signal),
}

pub(super) struct RemoteViews {
    pub monitors: MonitorRegistry,
    pub(super) filter: Entity<InputState>,
    _filter_events: Subscription,
    reset_filter: bool,
    polling: Option<Poll>,
    data_target: Option<(OpsKind, SessionId, bool)>,
    data: Option<Data>,
    selected: Option<Selection>,
    pending: Option<Action>,
    process_order: ProcessOrder,
    ports: bool,
    container_tab: usize,
    container_group_filter: ContainerGroupFilter,
    action_in_flight: bool,
}

impl RemoteViews {
    pub fn new(
        lang: pipit_core::ResolvedLanguage,
        window: &mut Window,
        cx: &mut Context<AppShell>,
    ) -> Self {
        let filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(lang, "Filter…", "筛选…"))
        });
        let filter_events = cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            monitors: MonitorRegistry::default(),
            filter,
            _filter_events: filter_events,
            reset_filter: false,
            polling: None,
            data_target: None,
            data: None,
            selected: None,
            pending: None,
            process_order: ProcessOrder::Cpu,
            ports: false,
            container_tab: 0,
            container_group_filter: ContainerGroupFilter::All,
            action_in_flight: false,
        }
    }

    pub fn reset_ops_view(&mut self) {
        self.reset_filter = true;
        self.polling = None;
        self.data_target = None;
        self.data = None;
        self.selected = None;
        self.pending = None;
        self.container_group_filter = ContainerGroupFilter::All;
    }

    // Tool switches do not always have a Window; clear the input before its next frame.
    pub(super) fn sync_filter(&mut self, window: &mut Window, cx: &mut Context<AppShell>) {
        if std::mem::take(&mut self.reset_filter) {
            self.filter.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    pub fn cancel_pending(&mut self) {
        self.pending = None;
    }
}

impl AppShell {
    fn remote_connection(&self, session: SessionId) -> Option<SshConnectionHandle> {
        if self.registry.get(session)?.metadata().ephemeral { return None; }
        (self.registry.get(session)?.metadata().state == SessionState::Running)
            .then(|| self.session_drawers.get(&session)?.ssh_conn.clone())
            .flatten()
    }

    fn ops_target(&self) -> Option<(SessionId, SshConnectionHandle)> {
        let session = self.contextual_session()?;
        Some((session, self.remote_connection(session)?))
    }

    fn monitor_targets(&self) -> Vec<MonitorTarget> {
        self.registry
            .list()
            .into_iter()
            .filter_map(|meta| {
                let connection = self.remote_connection(meta.id)?;
                let identity = meta
                    .destination
                    .as_ref()
                    .map(|target| target.address.clone())
                    .filter(|address| !address.is_empty())
                    .unwrap_or_else(|| meta.id.to_string());
                Some(MonitorTarget {
                    session: meta.id,
                    host_profile_id: meta
                        .destination
                        .as_ref()
                        .and_then(|target| target.host_profile_id),
                    identity,
                    connection,
                })
            })
            .collect()
    }

    pub(super) fn sync_remote_ops(&mut self, visible: bool, cx: &mut Context<Self>) {
        let inline_hosts = self.sync_hosts_telemetry(visible, cx);
        let active = visible && !self.workspace_ui_locked();
        let settings = &self.settings.remote_monitoring;
        let mini = (active && self.active_right_tool == Some(RightRailTool::Monitor))
            .then(|| self.contextual_session())
            .flatten();
        if mini.is_some() || !inline_hosts.is_empty() {
            let targets = self.monitor_targets();
            let visible: HashSet<_> = targets
                .iter()
                .filter(|target| {
                    mini == Some(target.session)
                        || target
                            .host_profile_id
                            .is_some_and(|id| inline_hosts.contains(&id))
                })
                .map(|target| target.session)
                .collect();
            self.remote_views.monitors.reconcile(
                targets,
                &visible,
                [
                    settings.metrics_interval(),
                    settings.accelerators_interval(),
                ],
                &self.tokio_handle,
            );
        } else {
            self.remote_views.monitors.pause();
        }

        let ops_kind =
            active
                .then_some(self.active_right_tool)
                .flatten()
                .and_then(|tool| match tool {
                    RightRailTool::Containers => Some(OpsKind::Containers),
                    RightRailTool::Processes => Some(OpsKind::Processes),
                    _ => None,
                });
        let context = ops_kind.and_then(|kind| {
            self.ops_target()
                .map(|(id, connection)| (kind, id, connection))
        });
        let Some((kind, session, connection)) = context else {
            self.remote_views.polling = None;
            self.remote_views.data_target = None;
            self.remote_views.data = None;
            self.remote_views.selected = None;
            return;
        };
        let interval = if kind == OpsKind::Containers {
            settings.containers_interval()
        } else {
            settings.processes_interval()
        };
        let ports = self.remote_views.ports;
        if self.remote_views.polling.as_ref().is_some_and(|poll| {
            poll.kind == kind
                && poll.session == session
                && poll.ports == ports
                && poll.interval == interval
                && poll.connection.same_connection(&connection)
        }) {
            return;
        }
        let target_key = (kind, session, ports);
        let same_target = self.remote_views.data_target == Some(target_key);
        if !same_target {
            self.remote_views.data = None;
            self.remote_views.selected = None;
            self.remote_views.container_group_filter = ContainerGroupFilter::All;
        }
        self.remote_views.data_target = Some(target_key);
        let has_existing_data = same_target && self.remote_views.data.is_some();
        let key = Uuid::new_v4();
        let stop = CancellationToken::new();
        self.remote_views.polling = Some(Poll {
            key,
            session,
            kind,
            connection: connection.clone(),
            interval,
            ports,
            stop: stop.clone(),
        });
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        self.tokio_handle.spawn(async move {
            let host = RemoteOps(connection);
            let mut engine = None;
            let mut sent_initial_containers = has_existing_data;
            while !stop.is_cancelled() {
                let data = match kind {
                    OpsKind::Containers => {
                        let status = match engine.clone() {
                            Some(status) => Ok(status),
                            None => host.detect_engine(&stop).await,
                        };
                        match status {
                            Ok(Availability::Ready(kind, version)) => {
                                engine = Some(Availability::Ready(kind, version.clone()));
                                match host.inventory_core(kind, &stop).await {
                                    Ok(mut data) => {
                                        if !sent_initial_containers {
                                            let _ = sender.try_send(Data::Containers(
                                                Availability::Ready(kind, version.clone()),
                                                data.clone(),
                                            ));
                                            sent_initial_containers = true;
                                        }
                                        if data.has_running_containers() && !stop.is_cancelled() {
                                            if let Ok(stats) =
                                                host.container_stats(kind, &stop).await
                                            {
                                                data.apply_stats(&stats);
                                            }
                                        }
                                        Ok(Data::Containers(
                                            Availability::Ready(kind, version),
                                            data,
                                        ))
                                    }
                                    Err(error) => Err(error),
                                }
                            }
                            Ok(status) => {
                                let _ =
                                    sender.try_send(Data::Containers(status, Inventory::default()));
                                break;
                            }
                            Err(error) => Err(error),
                        }
                    }
                    OpsKind::Processes if ports => {
                        host.listening_ports(&stop).await.map(Data::Ports)
                    }
                    OpsKind::Processes => host.processes(&stop).await.map(Data::Processes),
                };
                if stop.is_cancelled() {
                    break;
                }
                let data = data.unwrap_or_else(|error| Data::Error(error.to_string()));
                if sender.is_closed() {
                    break;
                }
                let _ = sender.try_send(data);
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = tokio::time::sleep(interval) => {},
                }
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(data) = receiver.recv().await {
                if this
                    .update(cx, |this, cx| {
                        if this
                            .remote_views
                            .polling
                            .as_ref()
                            .is_some_and(|poll| poll.key == key)
                        {
                            this.remote_views.data = Some(data);
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn select_remote_detail(
        &mut self,
        title: String,
        container_id: Option<String>,
        mode: SelectionMode,
        initial_detail: Detail,
        logs: Option<LogSession>,
    ) -> (Uuid, CancellationToken) {
        let id = Uuid::new_v4();
        let stop = CancellationToken::new();
        let logs_scroll = ScrollHandle::new();
        if matches!(mode, SelectionMode::Logs) {
            logs_scroll.set_offset(point(px(0.0), px(-1_000_000.0)));
        }
        self.remote_views.selected = Some(Selection {
            id,
            title,
            container_id,
            mode,
            detail: initial_detail,
            reveal_environment: false,
            stop: stop.clone(),
            logs,
            logs_scroll,
        });
        (id, stop)
    }

    fn update_remote_detail(&mut self, id: Uuid, detail: Detail, cx: &mut Context<Self>) {
        if let Some(selected) = &mut self.remote_views.selected
            && selected.id == id
        {
            let auto_scroll = matches!(detail, Detail::Logs(_))
                && selected.logs.as_ref().is_some_and(|logs| logs.following);
            selected.detail = detail;
            if auto_scroll {
                selected
                    .logs_scroll
                    .set_offset(point(px(0.0), px(-1_000_000.0)));
            }
            cx.notify();
        }
    }

    fn copy_remote_text(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.toast_message = Some(tr(self.lang(), "Copied to clipboard", "已复制到剪贴板").into());
        cx.notify();
    }

    fn inspect_container(&mut self, engine: Engine, container: Container, cx: &mut Context<Self>) {
        if self.remote_views.selected.as_ref().is_some_and(|selected| {
            selected.mode == SelectionMode::Details
                && selected.container_id.as_deref() == Some(container.id.as_str())
        }) {
            self.remote_views.selected = None;
            cx.notify();
            return;
        }
        let Some((_, connection)) = self.ops_target() else {
            return;
        };
        let (id, stop) = self.select_remote_detail(
            container.name,
            Some(container.id.clone()),
            SelectionMode::Details,
            Detail::Loading,
            None,
        );
        let task = self.tokio_handle.spawn(async move {
            RemoteOps(connection)
                .inspect_container(engine, &container.id, &stop)
                .await
        });
        let lang = self.lang();
        cx.spawn(async move |this, cx| {
            let detail = match task.await {
                Ok(Ok(data)) => Detail::Container(data),
                Ok(Err(error)) => Detail::Error(error.to_string()),
                Err(_) => Detail::Error(
                    tr(
                        lang,
                        "Container inspection was interrupted",
                        "容器详情查询已中断",
                    )
                    .into(),
                ),
            };
            let _ = this.update(cx, |this, cx| this.update_remote_detail(id, detail, cx));
        })
        .detach();
        cx.notify();
    }

    fn inspect_process(&mut self, process: Process, cx: &mut Context<Self>) {
        let Some((_, connection)) = self.ops_target() else {
            return;
        };
        let (id, stop) = self.select_remote_detail(
            format!("{} · PID {}", process.name, process.pid),
            None,
            SelectionMode::Details,
            Detail::Loading,
            None,
        );
        let task = self.tokio_handle.spawn(async move {
            let data = RemoteOps(connection)
                .process_details(process.pid, &stop)
                .await;
            (process, data)
        });
        let lang = self.lang();
        cx.spawn(async move |this, cx| {
            let detail = match task.await {
                Ok((process, Ok(data))) => Detail::Process(process, data),
                Ok((_, Err(error))) => Detail::Error(error.to_string()),
                Err(_) => Detail::Error(
                    tr(
                        lang,
                        "Process inspection was interrupted",
                        "进程详情查询已中断",
                    )
                    .into(),
                ),
            };
            let _ = this.update(cx, |this, cx| this.update_remote_detail(id, detail, cx));
        })
        .detach();
        cx.notify();
    }

    fn open_container_logs(
        &mut self,
        engine: Engine,
        container_id: String,
        label: String,
        lines: usize,
        follow: bool,
        toggle_if_open: bool,
        cx: &mut Context<Self>,
    ) {
        if toggle_if_open
            && self.remote_views.selected.as_ref().is_some_and(|selected| {
                selected.mode == SelectionMode::Logs
                    && selected.container_id.as_deref() == Some(container_id.as_str())
            })
        {
            self.remote_views.selected = None;
            cx.notify();
            return;
        }
        let Some((_, connection)) = self.ops_target() else {
            return;
        };
        let (id, stop) = self.select_remote_detail(
            label,
            Some(container_id.clone()),
            SelectionMode::Logs,
            Detail::Logs(String::new()),
            Some(LogSession {
                engine,
                container_id: container_id.clone(),
                lines,
                following: follow,
            }),
        );
        let (sender, mut updates) = tokio::sync::watch::channel(String::new());
        let task = self.tokio_handle.spawn(async move {
            RemoteOps(connection)
                .stream_container_logs(engine, &container_id, lines, follow, &stop, sender)
                .await
        });
        cx.spawn(async move |this, cx| {
            while updates.changed().await.is_ok() {
                let log = strip_ansi_escapes(&updates.borrow_and_update());
                if this
                    .update(cx, |this, cx| {
                        this.update_remote_detail(id, Detail::Logs(log), cx)
                    })
                    .is_err()
                {
                    return;
                }
            }
            match task.await {
                Ok(Ok(())) => {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(selected) = &mut this.remote_views.selected
                            && selected.id == id
                            && let Some(logs) = &mut selected.logs
                        {
                            logs.following = false;
                            cx.notify();
                        }
                    });
                }
                Ok(Err(error)) => {
                    let _ = this.update(cx, |this, cx| {
                        this.update_remote_detail(id, Detail::Error(error.to_string()), cx)
                    });
                }
                Err(_) => {}
            }
        })
        .detach();
        cx.notify();
    }

    fn open_container_terminal(
        &mut self,
        engine: Engine,
        container: Container,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((session, connection)) = self.ops_target() else {
            return;
        };
        let Ok(command) = RemoteOps::container_shell(engine, &container.id) else {
            return;
        };
        let title = format!("{} · {}", engine.command(), container.name);
        let size = TerminalSize::new(100, 30);
        let runtime = self.tokio_handle.clone();
        let parent = connection.clone();
        let operation = self.tokio_handle.spawn(async move {
            SshTransport::open_command_pty(parent, size, &command, &runtime).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = operation.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this
                    .remote_connection(session)
                    .is_some_and(|active| active.same_connection(&connection))
                    || this.vault_lock_screen
                {
                    return;
                }
                match result {
                    Ok(Ok(transport)) => {
                        let destination = this
                            .registry
                            .get(session)
                            .and_then(|handle| handle.metadata().destination)
                            .map(|target| SessionDestination {
                                host_profile_id: None,
                                address: format!("{} · {title}", target.address),
                                temporary_ssh: false,
                            });
                        let group_label = tr(this.lang(), "Containers", "容器").into();
                        this.mount_terminal_transport(
                            title,
                            Some(group_label),
                            destination,
                            Arc::new(transport),
                            size,
                            None,
                            window,
                            cx,
                        );
                        if matches!(
                            this.active_right_tool,
                            Some(
                                RightRailTool::Monitor
                                    | RightRailTool::Containers
                                    | RightRailTool::Processes
                                    | RightRailTool::Tunnels
                            )
                        ) {
                            this.active_right_tool = None;
                        }
                    }
                    _ => {
                        this.toast_message = Some(
                            tr(
                                this.lang(),
                                "Unable to open container terminal",
                                "无法打开容器终端",
                            )
                            .into(),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_remote_action(
        &mut self,
        title: String,
        target: String,
        kind: ActionKind,
        cx: &mut Context<Self>,
    ) {
        if self.active_modal.is_some()
            || self.remote_views.action_in_flight
            || self.workspace_ui_locked()
        {
            return;
        }
        if let Some((session, connection)) = self.ops_target() {
            self.remote_views.pending = Some(Action {
                title,
                target,
                session,
                connection,
                kind,
            });
            self.active_modal = Some(ActiveModal::RemoteConfirmation);
            cx.notify();
        }
    }

    fn run_remote_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(action) = self.remote_views.pending.take() else {
            return;
        };
        self.dismiss_modal(window, cx);
        if self.vault_lock_screen
            || !self
                .remote_connection(action.session)
                .is_some_and(|active| active.same_connection(&action.connection))
        {
            return;
        }
        self.remote_views.action_in_flight = true;
        let task = self.tokio_handle.spawn(async move {
            let host = RemoteOps(action.connection);
            let stop = CancellationToken::new();
            match action.kind {
                ActionKind::Container(engine, id, verb) => {
                    host.container_action(engine, id.as_deref(), verb, &stop)
                        .await
                }
                ActionKind::Signal(_, details, signal) => {
                    host.signal(&details, signal, &stop).await
                }
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.remote_views.action_in_flight = false;
                this.toast_message = Some(match result {
                    Ok(Ok(())) => tr(this.lang(), "Remote action completed", "远端操作完成").into(),
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => tr(
                        this.lang(),
                        "Remote action was interrupted",
                        "远端操作已中断",
                    )
                    .into(),
                });
                this.remote_views.polling = None;
                this.sync_remote_ops(window.is_visible(), cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl AppShell {
    /// Sidebar-native Containers & Compose drawer for the right inspector.
    pub(super) fn render_containers_drawer(&self, cx: &mut Context<Self>) -> AnyElement {
        self.render_ops_drawer(OpsKind::Containers, cx)
    }

    /// Sidebar-native Processes & Ports drawer for the right inspector.
    pub(super) fn render_processes_drawer(&self, cx: &mut Context<Self>) -> AnyElement {
        self.render_ops_drawer(OpsKind::Processes, cx)
    }

    fn render_ops_drawer(&self, kind: OpsKind, cx: &mut Context<Self>) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);

        if self.ops_target().is_none() {
            return v_flex()
                .size_full()
                .p(px(SPACE_2))
                .gap(px(SPACE_2))
                .child(
                    surface_card(&palette)
                        .w_full()
                        .min_w_0()
                        .p(px(10.0))
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(lang, "SSH Session Required", "需要 SSH 会话")),
                        )
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.text_muted)
                                .child(tr(
                                    lang,
                                    "Connect to an active SSH host to inspect remote resources.",
                                    "请先连接一个活跃的 SSH 主机以查看远端资源。",
                                )),
                        ),
                )
                .into_any_element();
        }

        let query = self
            .remote_views
            .filter
            .read(cx)
            .value()
            .trim()
            .to_lowercase();

        let refresh_btn = Button::new(match kind {
            OpsKind::Containers => "remote-containers-refresh",
            OpsKind::Processes => "remote-processes-refresh",
        })
        .ghost()
        .small()
        .icon(IconName::RefreshCw)
        .tooltip(tr(lang, "Refresh", "刷新"))
        .on_click(cx.listener(|this, _, window, cx| {
            this.remote_views.polling = None;
            this.sync_remote_ops(window.is_visible(), cx);
            cx.notify();
        }));

        let top_controls: AnyElement = match kind {
            OpsKind::Containers => {
                let engine_chip = match &self.remote_views.data {
                    Some(Data::Containers(Availability::Ready(engine, version), _)) => {
                        let short_ver = version.split_whitespace().next().unwrap_or(version);
                        status_chip(
                            format!("{} {}", engine.command(), short_ver),
                            StatusChip::Ok,
                            &palette,
                        )
                        .into_any_element()
                    }
                    _ => div()
                        .text_size(palette.font_micro())
                        .text_color(palette.text_muted)
                        .child(tr(lang, "Docker / Podman", "Docker / Podman"))
                        .into_any_element(),
                };
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_1))
                    .child(engine_chip)
                    .child(refresh_btn)
                    .into_any_element()
            }
            OpsKind::Processes => {
                let ports = self.remote_views.ports;
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_1))
                    .child(
                        segmented_shell(&palette)
                            .child(
                                segmented_option(
                                    "remote-proc-mode-processes",
                                    tr(lang, "Processes", "进程"),
                                    !ports,
                                    &palette,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        if this.remote_views.ports {
                                            this.remote_views.ports = false;
                                            this.remote_views.filter.update(cx, |input, cx| input.set_value("", window, cx));
                                            this.sync_remote_ops(window.is_visible(), cx);
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                            .child(
                                segmented_option(
                                    "remote-proc-mode-ports",
                                    tr(lang, "Ports", "端口"),
                                    ports,
                                    &palette,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        if !this.remote_views.ports {
                                            this.remote_views.ports = true;
                                            this.remote_views.filter.update(cx, |input, cx| input.set_value("", window, cx));
                                            this.sync_remote_ops(window.is_visible(), cx);
                                            cx.notify();
                                        }
                                    },
                                )),
                            ),
                    )
                    .child(refresh_btn)
                    .into_any_element()
            }
        };

        let body: AnyElement = match &self.remote_views.data {
            None => v_flex()
                .w_full()
                .min_w_0()
                .py(px(20.0))
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(lang, "Collecting remote data…", "正在读取远端数据…")),
                )
                .into_any_element(),
            Some(Data::Error(error)) => surface_card(&palette)
                .w_full()
                .min_w_0()
                .p(px(10.0))
                .gap(px(4.0))
                .border_color(palette.danger_fg.opacity(0.45))
                .bg(palette.danger_bg)
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.danger_fg)
                        .child(tr(lang, "Collection Failed", "数据采集失败")),
                )
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .text_color(palette.danger_fg)
                        .child(error.clone()),
                )
                .into_any_element(),
            Some(Data::Containers(status, inventory)) => {
                self.render_container_inventory(status, inventory, &query, cx)
            }
            Some(Data::Processes(items)) => self.render_process_list(items, &query, cx),
            Some(Data::Ports(items)) => self.render_ports_list(items, &query, cx),
        };

        let scroll_id = match kind {
            OpsKind::Containers => "remote-containers-scroll",
            OpsKind::Processes => "remote-processes-scroll",
        };

        v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .p(px(SPACE_2))
            .gap(px(SPACE_2))
            .child(
                v_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_2))
                    .child(top_controls)
                    .child(
                        div().w_full().min_w_0().child(
                            small_input(&self.remote_views.filter)
                                .prefix(
                                    Icon::new(IconName::Search)
                                        .xsmall()
                                        .text_color(palette.text_muted),
                                )
                                .cleanable(true),
                        ),
                    ),
            )
            .child(
                v_flex()
                    .id(scroll_id)
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .w_full()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .gap(px(SPACE_2))
                    .when_some(
                        (kind == OpsKind::Processes)
                            .then(|| self.render_remote_detail(&query, cx))
                            .flatten(),
                        |el, detail| el.child(detail),
                    )
                    .child(body),
            )
            .into_any_element()
    }

    fn render_ports_list(
        &self,
        items: &[ListeningPort],
        query: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let filtered: Vec<_> = items
            .iter()
            .filter_map(|port| {
                let address = if port.address.contains(':') {
                    format!("[{}]:{}", port.address, port.port)
                } else {
                    format!("{}:{}", port.address, port.port)
                };
                let name = port.process.as_deref().unwrap_or("—");
                let pid = port.pid.map(|pid| format!("PID {pid}")).unwrap_or_default();
                let hay = format!("{} {address} {name} {pid}", port.protocol).to_lowercase();
                hay.contains(query)
                    .then(|| (port.protocol.to_uppercase(), address, name.to_owned(), pid))
            })
            .take(300)
            .collect();

        if filtered.is_empty() {
            return div()
                .w_full()
                .py(px(16.0))
                .flex()
                .items_center()
                .justify_center()
                .text_center()
                .text_size(palette.font_caption())
                .text_color(palette.text_muted)
                .child(tr(lang, "No listening ports found.", "未发现监听端口。"))
                .into_any_element();
        }

        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.0))
            .children(filtered.into_iter().map(|(proto, address, name, pid)| {
                let proto_ink = palette.accent_ink(palette.bg_2.blend(palette.accent_soft));
                ops_row(&palette)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(palette.radius_badge())
                                    .bg(palette.accent_soft)
                                    .text_size(palette.font_micro())
                                    .font_family(crate::actions::ui_mono_font())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(proto_ink)
                                    .child(proto),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .font_family(crate::actions::ui_mono_font())
                                    .text_size(palette.font_caption())
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(address),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_secondary)
                                    .child(name),
                            )
                            .when(!pid.is_empty(), |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(crate::actions::ui_mono_font())
                                        .text_size(palette.font_micro())
                                        .text_color(palette.text_muted)
                                        .child(pid),
                                )
                            }),
                    )
            }))
            .into_any_element()
    }

    fn render_container_inventory(
        &self,
        status: &Availability,
        inventory: &Inventory,
        query: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let Availability::Ready(engine, _version) = status else {
            let (state, tone, text) = match status {
                Availability::Missing => (
                    tr(lang, "Not Installed", "未安装"),
                    StatusChip::Warn,
                    tr(
                        lang,
                        "Docker and Podman are unavailable on this host.",
                        "此主机未安装 Docker 或 Podman。",
                    ),
                ),
                Availability::PermissionDenied => (
                    tr(lang, "Permission Denied", "权限不足"),
                    StatusChip::Warn,
                    tr(
                        lang,
                        "The SSH user lacks permission to access the container engine.",
                        "当前 SSH 用户没有容器引擎访问权限。",
                    ),
                ),
                Availability::Unavailable => (
                    tr(lang, "Unreachable", "不可达"),
                    StatusChip::Error,
                    tr(
                        lang,
                        "The container engine is installed but unreachable.",
                        "容器引擎已安装，暂时无法连接。",
                    ),
                ),
                Availability::Ready(..) => unreachable!(),
            };
            return surface_card(&palette)
                .w_full()
                .min_w_0()
                .gap_2()
                .p_3()
                .rounded(palette.radius_card())
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(IconName::HardDrive)
                                .size(px(15.0))
                                .text_color(palette.text_muted),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(palette.font_caption())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(lang, "Engine unavailable", "容器引擎不可用")),
                        )
                        .child(status_chip(state, tone, &palette)),
                )
                .child(
                    div()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(text),
                )
                .into_any_element();
        };
        let engine = *engine;
        let active = self.remote_views.container_tab.min(1);

        let tabs = segmented_shell(&palette).w_full().children(
            [
                format!(
                    "{} {}",
                    tr(lang, "Containers", "容器"),
                    inventory.containers.len()
                ),
                format!("{} {}", tr(lang, "Images", "镜像"), inventory.images.len()),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, label)| {
                segmented_option(
                    SharedString::from(format!("container-pane-{index}")),
                    label,
                    active == index,
                    &palette,
                )
                .flex_1()
                .justify_center()
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.remote_views.container_tab != index {
                        this.remote_views.container_tab = index;
                        this.remote_views.selected = None;
                        this.remote_views.filter.update(cx, |input, cx| input.set_value("", window, cx));
                        cx.notify();
                    }
                }))
            }),
        );

        let mut out = v_flex().w_full().min_w_0().gap(px(SPACE_2)).child(tabs);

        if active != 0 {
            let items = &inventory.images;
            let mut prune_bar = h_flex().w_full().flex_wrap().gap(px(SPACE_1)).child({
                let verb = ContainerAction::Prune;
                Button::new("remote-prune-images")
                    .xsmall()
                    .outline()
                    .label(tr(lang, verb.label(), verb.label_zh()))
                    .disabled(self.remote_views.action_in_flight)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm_remote_action(
                            engine.command().into(),
                            String::new(),
                            ActionKind::Container(engine, None, verb),
                            cx,
                        );
                    }))
            });
            if engine == Engine::Docker {
                let verb = ContainerAction::PruneBuildCache;
                prune_bar = prune_bar.child(
                    Button::new("remote-prune-build-cache")
                        .xsmall()
                        .outline()
                        .label(tr(lang, verb.label(), verb.label_zh()))
                        .disabled(self.remote_views.action_in_flight)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.confirm_remote_action(
                                engine.command().into(),
                                String::new(),
                                ActionKind::Container(engine, None, verb),
                                cx,
                            );
                        })),
                );
            }
            out = out.child(prune_bar);
            let filtered: Vec<_> = items
                .iter()
                .filter(|text| text.to_lowercase().contains(query))
                .take(300)
                .collect();
            if filtered.is_empty() {
                return out
                    .child(
                        div()
                            .w_full()
                            .py(px(16.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_center()
                            .text_size(palette.font_caption())
                            .text_color(palette.text_muted)
                            .child(tr(lang, "No matching images.", "没有匹配的镜像。")),
                    )
                    .into_any_element();
            }
            return out
                .children(filtered.into_iter().map(|row| {
                    ops_row(&palette).child(
                        truncate_text(row.clone())
                            .w_full()
                            .font_family(crate::actions::ui_mono_font())
                            .text_size(palette.font_micro())
                            .text_color(palette.text_primary),
                    )
                }))
                .into_any_element();
        }

        // Build ordered group filter pills: All, root (first if present), other Compose projects, Standalone
        let mut group_options: Vec<(ContainerGroupFilter, String)> = vec![(
            ContainerGroupFilter::All,
            format!("{} {}", tr(lang, "All", "全部"), inventory.containers.len()),
        )];
        let mut seen_projects: Vec<String> = Vec::new();
        let mut standalone_count = 0usize;
        for item in &inventory.containers {
            match &item.project {
                Some(project) => {
                    if !seen_projects.contains(project) {
                        seen_projects.push(project.clone());
                    }
                }
                None => standalone_count += 1,
            }
        }
        for project in seen_projects {
            let count = inventory
                .containers
                .iter()
                .filter(|item| item.project.as_deref() == Some(project.as_str()))
                .count();
            group_options.push((
                ContainerGroupFilter::Project(project.clone()),
                format!("{project} {count}"),
            ));
        }
        if standalone_count > 0 {
            group_options.push((
                ContainerGroupFilter::Standalone,
                format!("{} {standalone_count}", tr(lang, "Standalone", "独立容器")),
            ));
        }
        let active_group = if group_options
            .iter()
            .any(|(kind, _)| kind == &self.remote_views.container_group_filter)
        {
            self.remote_views.container_group_filter.clone()
        } else {
            ContainerGroupFilter::All
        };
        if group_options.len() > 2 {
            out = out.child(
                h_flex().w_full().flex_wrap().gap(px(4.0)).children(
                    group_options
                        .into_iter()
                        .enumerate()
                        .map(|(ix, (group, label))| {
                            let is_active = group == active_group;
                            let active_ink =
                                palette.accent_ink(palette.card.blend(palette.accent_soft));
                            let hover_bg = palette.hover;
                            div()
                                .id(("container-group-filter", ix))
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(palette.radius_badge())
                                .border_1()
                                .whitespace_nowrap()
                                .cursor_pointer()
                                .text_size(palette.font_micro())
                                .font_weight(if is_active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .bg(if is_active {
                                    palette.accent_soft
                                } else {
                                    palette.bg_2
                                })
                                .border_color(if is_active {
                                    palette.accent_line
                                } else {
                                    palette.border_subtle
                                })
                                .text_color(if is_active {
                                    active_ink
                                } else {
                                    palette.text_secondary
                                })
                                .when(!is_active, |el| el.hover(move |s| s.bg(hover_bg)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remote_views.container_group_filter = group.clone();
                                    cx.notify();
                                }))
                                .child(label)
                        }),
                ),
            );
        }

        let mut previous = None::<&str>;
        for (index, item) in inventory
            .containers
            .iter()
            .filter(|item| match &active_group {
                ContainerGroupFilter::All => true,
                ContainerGroupFilter::Project(project) => {
                    item.project.as_deref() == Some(project.as_str())
                }
                ContainerGroupFilter::Standalone => item.project.is_none(),
            })
            .filter(|item| {
                format!(
                    "{} {} {} {} {}",
                    item.name,
                    item.state,
                    item.image,
                    item.project.as_deref().unwrap_or_default(),
                    item.service.as_deref().unwrap_or_default()
                )
                .to_lowercase()
                .contains(query)
            })
            .take(300)
            .enumerate()
        {
            let project =
                item.project
                    .as_deref()
                    .unwrap_or(tr(lang, "Standalone containers", "独立容器"));
            if previous != Some(project) {
                previous = Some(project);
                out = out.child(
                    div()
                        .pt(px(2.0))
                        .text_size(palette.font_micro())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(project.to_owned()),
                );
            }
            let inspect = item.clone();
            let log_id = item.id.clone();
            let log_title = item.name.clone();
            let terminal = item.clone();
            let (state_label, state_tone) = container_state(&item.state, lang);
            let is_running = matches!(
                item.state.trim().to_ascii_lowercase().as_str(),
                "running" | "up"
            );
            let lifecycle_ops: [ContainerAction; 3] = if is_running {
                [
                    ContainerAction::Stop,
                    ContainerAction::Restart,
                    ContainerAction::Remove,
                ]
            } else {
                [
                    ContainerAction::Start,
                    ContainerAction::Restart,
                    ContainerAction::Remove,
                ]
            };

            let is_selected_details = self.remote_views.selected.as_ref().is_some_and(|s| {
                s.mode == SelectionMode::Details
                    && s.container_id.as_deref() == Some(item.id.as_str())
            });
            let is_selected_logs = self.remote_views.selected.as_ref().is_some_and(|s| {
                s.mode == SelectionMode::Logs && s.container_id.as_deref() == Some(item.id.as_str())
            });

            let actions = h_flex()
                .w_full()
                .min_w_0()
                .pt(px(4.0))
                .border_t_1()
                .border_color(palette.border_hairline)
                .items_center()
                .justify_between()
                .gap(px(2.0))
                .child(
                    h_flex()
                        .gap(px(2.0))
                        .items_center()
                        .child(
                            Button::new(("container-details", index))
                                .ghost()
                                .xsmall()
                                .selected(is_selected_details)
                                .icon(IconName::Eye)
                                .tooltip(tr(lang, "Inspect", "详情"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.inspect_container(engine, inspect.clone(), cx)
                                })),
                        )
                        .child(
                            Button::new(("container-logs", index))
                                .ghost()
                                .xsmall()
                                .selected(is_selected_logs)
                                .icon(IconName::FileText)
                                .tooltip(tr(lang, "Logs", "日志"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_container_logs(
                                        engine,
                                        log_id.clone(),
                                        log_title.clone(),
                                        200,
                                        true,
                                        true,
                                        cx,
                                    )
                                })),
                        )
                        .child(
                            Button::new(("container-terminal", index))
                                .ghost()
                                .xsmall()
                                .icon(IconName::SquareTerminal)
                                .tooltip(tr(lang, "Terminal", "进入终端"))
                                .disabled(!is_running)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_container_terminal(
                                        engine,
                                        terminal.clone(),
                                        window,
                                        cx,
                                    )
                                })),
                        ),
                )
                .child(h_flex().gap(px(2.0)).items_center().children(
                    lifecycle_ops.into_iter().enumerate().map(|(op, verb)| {
                        let id = item.id.clone();
                        let name = item.name.clone();
                        let icon = match verb {
                            ContainerAction::Start => IconName::Play,
                            ContainerAction::Stop => IconName::Square,
                            ContainerAction::Restart => IconName::RefreshCw,
                            ContainerAction::Remove => IconName::Delete,
                            _ => IconName::Ellipsis,
                        };
                        let btn = Button::new(("container-action", index * 4 + op))
                            .xsmall()
                            .icon(icon)
                            .tooltip(tr(lang, verb.label(), verb.label_zh()))
                            .disabled(self.remote_views.action_in_flight)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm_remote_action(
                                    name.clone(),
                                    id.clone(),
                                    ActionKind::Container(engine, Some(id.clone()), verb),
                                    cx,
                                );
                            }));
                        if matches!(verb, ContainerAction::Remove) {
                            btn.danger()
                        } else {
                            btn.ghost()
                        }
                    }),
                ));

            out = out.child(
                ops_row(&palette)
                    .gap(px(6.0))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(palette.font_caption())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(item.name.clone()),
                            )
                            .child(status_chip(state_label, state_tone, &palette)),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .truncate()
                            .font_family(crate::actions::ui_mono_font())
                            .text_size(palette.font_micro())
                            .text_color(palette.text_muted)
                            .child(item.image.clone()),
                    )
                    .when_some(item.resources.as_ref(), |row, usage| {
                        row.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .font_family(crate::actions::ui_mono_font())
                                .text_size(palette.font_micro())
                                .text_color(palette.text_secondary)
                                .child(format!("CPU {} · {}", usage.cpu, usage.memory)),
                        )
                    })
                    .child(actions),
            );
            if is_selected_details || is_selected_logs {
                if let Some(detail_panel) = self.render_remote_detail(query, cx) {
                    out = out.child(detail_panel);
                }
            }
        }
        if previous.is_none() {
            out = out.child(
                div()
                    .w_full()
                    .py(px(16.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_center()
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(tr(lang, "No matching containers.", "没有匹配的容器。")),
            );
        }
        out.into_any_element()
    }

    fn render_process_list(
        &self,
        rows: &[Process],
        query: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let sort = self.remote_views.process_order;
        let mut rows: Vec<_> = rows
            .iter()
            .filter(|row| {
                query.is_empty()
                    || format!("{} {} {} {}", row.pid, row.name, row.user, row.command)
                        .to_lowercase()
                        .contains(query)
            })
            .collect();
        rows.sort_by(|a, b| {
            match sort {
                ProcessOrder::Cpu => b.cpu.total_cmp(&a.cpu),
                ProcessOrder::Memory => b.memory.total_cmp(&a.memory),
                ProcessOrder::Pid => a.pid.cmp(&b.pid),
                ProcessOrder::Name => a.name.cmp(&b.name),
            }
            .then_with(|| a.pid.cmp(&b.pid))
        });

        let sort_bar = segmented_shell(&palette).w_full().children(
            [
                (ProcessOrder::Cpu, "CPU"),
                (ProcessOrder::Memory, tr(lang, "RAM", "内存")),
                (ProcessOrder::Pid, "PID"),
                (ProcessOrder::Name, tr(lang, "Name", "名称")),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (kind, name))| {
                segmented_option(
                    SharedString::from(format!("process-sort-{index}")),
                    name,
                    sort == kind,
                    &palette,
                )
                .flex_1()
                .justify_center()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.remote_views.process_order = kind;
                    cx.notify();
                }))
            }),
        );

        let mut list = v_flex().w_full().min_w_0().gap(px(6.0)).child(sort_bar);
        if rows.is_empty() {
            return list
                .child(
                    div()
                        .w_full()
                        .py(px(16.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_center()
                        .text_size(palette.font_caption())
                        .text_color(palette.text_muted)
                        .child(tr(lang, "No matching processes.", "没有匹配的进程。")),
                )
                .into_any_element();
        }

        list = list.children(rows.into_iter().take(300).map(|process| {
            let details = process.clone();
            let hot = process.cpu >= 50.;
            ops_row(&palette)
                .gap(px(4.0))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(palette.radius_badge())
                                .bg(palette.bg_4)
                                .text_size(palette.font_micro())
                                .font_family(crate::actions::ui_mono_font())
                                .text_color(palette.text_muted)
                                .child(format!("{}", process.pid)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .truncate()
                                .text_size(palette.font_caption())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(process.name.clone()),
                        )
                        .when(hot, |row| {
                            row.child(status_chip(
                                tr(lang, "Hot", "高负载"),
                                StatusChip::Warn,
                                &palette,
                            ))
                        }),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .truncate()
                                .font_family(crate::actions::ui_mono_font())
                                .text_size(palette.font_micro())
                                .text_color(palette.text_secondary)
                                .child(format!(
                                    "CPU {:.1}% · {} MiB · {}",
                                    process.cpu,
                                    process.rss_kib / 1024,
                                    process.user
                                )),
                        )
                        .child(
                            Button::new(("remote-process-detail", process.pid))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Eye)
                                .tooltip(tr(lang, "Inspect", "详情"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.inspect_process(details.clone(), cx)
                                })),
                        ),
                )
        }));
        list.into_any_element()
    }

    fn render_remote_detail(&self, query: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let selected = self.remote_views.selected.as_ref()?;
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        let copy_payload = match &selected.detail {
            Detail::Container(detail) => {
                let mut sections = Vec::new();
                if !detail.mounts.is_empty() {
                    sections.push(format!("[Mounts]\n{}", detail.mounts.join("\n")));
                }
                if !detail.environment.is_empty() {
                    let env_lines: Vec<String> = detail
                        .environment
                        .iter()
                        .map(|line| {
                            if selected.reveal_environment {
                                line.clone()
                            } else {
                                format!(
                                    "{}=••••",
                                    line.split_once('=').map_or(line.as_str(), |(name, _)| name)
                                )
                            }
                        })
                        .collect();
                    sections.push(format!("[Environment]\n{}", env_lines.join("\n")));
                }
                (!sections.is_empty()).then(|| sections.join("\n\n"))
            }
            Detail::Process(_, detail) => Some(detail.command.clone()),
            Detail::Logs(log) => {
                let filtered = log
                    .lines()
                    .filter(|line| query.is_empty() || line.to_lowercase().contains(query))
                    .collect::<Vec<_>>()
                    .join("\n");
                (!filtered.is_empty()).then_some(filtered)
            }
            Detail::Loading | Detail::Error(_) => None,
        };

        let header_title = match selected.mode {
            SelectionMode::Details => {
                format!("{} · {}", selected.title, tr(lang, "Details", "详情"))
            }
            SelectionMode::Logs => format!("{} · {}", selected.title, tr(lang, "Logs", "日志")),
        };

        let mut block = surface_card(&palette)
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .gap(px(SPACE_2))
            .p(px(10.0))
            .border_color(palette.accent_line)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .justify_between()
                    .gap(px(4.0))
                    .items_center()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                Icon::new(match selected.mode {
                                    SelectionMode::Details => IconName::Info,
                                    SelectionMode::Logs => IconName::FileText,
                                })
                                .size(px(13.0))
                                .text_color(palette.accent_ink(palette.card)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_size(palette.font_caption())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(header_title),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(px(2.0))
                            .items_center()
                            .when_some(copy_payload, |bar, text| {
                                bar.child(
                                    Button::new("copy-remote-detail")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Copy)
                                        .tooltip(tr(lang, "Copy All", "复制全部"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.copy_remote_text(text.clone(), cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("close-remote-detail")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .tooltip(tr(lang, "Close", "关闭"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.remote_views.selected = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(div().w_full().h(px(1.0)).bg(palette.border_hairline));

        let code_bg = if palette.is_dark {
            palette.term_bg
        } else {
            palette.bg_2
        };
        let environment = match &selected.detail {
            Detail::Loading => {
                return Some(
                    block
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.text_muted)
                                .child(tr(lang, "Loading…", "正在加载…")),
                        )
                        .into_any_element(),
                );
            }
            Detail::Error(error) => {
                return Some(
                    block
                        .child(
                            div()
                                .text_size(palette.font_caption())
                                .text_color(palette.danger_fg)
                                .child(error.clone()),
                        )
                        .into_any_element(),
                );
            }
            Detail::Container(detail) => {
                block = block
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_size(palette.font_micro())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text_muted)
                                    .child(format!(
                                        "{} ({})",
                                        tr(lang, "Mounts", "挂载"),
                                        detail.mounts.len()
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_muted)
                                    .child(tr(lang, "Click row to copy", "点击行复制")),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("remote-mounts-scroll")
                            .w_full()
                            .min_w_0()
                            .max_h(px(130.0))
                            .overflow_y_scroll()
                            .overflow_x_scroll()
                            .p(px(6.0))
                            .rounded(palette.radius_control())
                            .bg(code_bg)
                            .gap(px(3.0))
                            .when(detail.mounts.is_empty(), |box_el| {
                                box_el.child(
                                    div()
                                        .text_size(palette.font_micro())
                                        .text_color(palette.text_muted)
                                        .child(tr(lang, "(none)", "（无挂载）")),
                                )
                            })
                            .children(detail.mounts.iter().enumerate().map(|(ix, row)| {
                                let copy_row = row.clone();
                                div()
                                    .id(("remote-mount-row", ix))
                                    .px(px(4.0))
                                    .py(px(2.0))
                                    .rounded(palette.radius_badge())
                                    .cursor_pointer()
                                    .hover(|el| el.bg(palette.hover))
                                    .whitespace_nowrap()
                                    .font_family(crate::actions::ui_mono_font())
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.copy_remote_text(copy_row.clone(), cx);
                                    }))
                                    .child(row.clone())
                            })),
                    );
                Some(&detail.environment)
            }
            Detail::Process(process, detail) => {
                let copy_cmd = detail.command.clone();
                block = block
                    .child(
                        div()
                            .id("remote-proc-cmd")
                            .w_full()
                            .min_w_0()
                            .overflow_x_scroll()
                            .p(px(6.0))
                            .rounded(palette.radius_control())
                            .bg(code_bg)
                            .cursor_pointer()
                            .hover(|el| el.bg(palette.hover))
                            .font_family(crate::actions::ui_mono_font())
                            .text_size(palette.font_micro())
                            .text_color(palette.text_primary)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.copy_remote_text(copy_cmd.clone(), cx);
                            }))
                            .child(detail.command.clone()),
                    )
                    .child(
                        h_flex().w_full().flex_wrap().gap(px(SPACE_1)).children(
                            [Signal::Terminate, Signal::Kill]
                                .into_iter()
                                .enumerate()
                                .map(|(index, signal)| {
                                    let cmd =
                                        ActionKind::Signal(process.clone(), detail.clone(), signal);
                                    let label = selected.title.clone();
                                    let btn = Button::new(("process-signal", index))
                                        .xsmall()
                                        .label(signal.label())
                                        .disabled(self.remote_views.action_in_flight)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.confirm_remote_action(
                                                label.clone(),
                                                String::new(),
                                                cmd.clone(),
                                                cx,
                                            );
                                        }));
                                    if matches!(signal, Signal::Kill) {
                                        btn.danger()
                                    } else {
                                        btn.outline()
                                    }
                                }),
                        ),
                    );
                detail.environment.as_ref()
            }
            Detail::Logs(log) => {
                let filtered = log
                    .lines()
                    .filter(|line| query.is_empty() || line.to_lowercase().contains(query))
                    .collect::<Vec<_>>()
                    .join("\n");
                if let Some(logs) = &selected.logs {
                    block = block.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(SPACE_1))
                            .child(status_chip(
                                if logs.following {
                                    tr(lang, "Following", "实时跟随")
                                } else {
                                    tr(lang, "Paused", "已停止跟随")
                                },
                                if logs.following {
                                    StatusChip::Ok
                                } else {
                                    StatusChip::Neutral
                                },
                                &palette,
                            ))
                            .child(
                                div()
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_muted)
                                    .child(format!(
                                        "{} {} {}",
                                        tr(lang, "Latest", "最近"),
                                        logs.lines,
                                        tr(lang, "lines", "行"),
                                    )),
                            ),
                    );
                }
                block = block.child(
                    div()
                        .id("remote-logs-body")
                        .track_scroll(&selected.logs_scroll)
                        .w_full()
                        .min_w_0()
                        .max_h(px(240.0))
                        .overflow_y_scroll()
                        .overflow_x_scroll()
                        .p(px(6.0))
                        .rounded(palette.radius_control())
                        .bg(code_bg)
                        .text_size(palette.font_micro())
                        .text_color(palette.text_secondary)
                        .font_family(crate::actions::ui_mono_font())
                        .child(if filtered.is_empty() {
                            tr(lang, "(no log output)", "（暂无日志输出）").to_owned()
                        } else {
                            filtered
                        }),
                );
                if let Some(logs) = &selected.logs {
                    let id = logs.container_id.clone();
                    let engine = logs.engine;
                    let title = selected.title.clone();
                    let following = logs.following;
                    let current_lines = logs.lines;
                    let next_lines = match current_lines {
                        0..=200 => Some(500),
                        201..=500 => Some(1000),
                        501..=1999 => Some(2000),
                        _ => None,
                    };
                    let toggle_id = id.clone();
                    let toggle_title = title.clone();
                    block = block.child(
                        h_flex()
                            .w_full()
                            .pt(px(2.0))
                            .gap(px(SPACE_1))
                            .child(
                                Button::new("remote-logs-follow-toggle")
                                    .flex_1()
                                    .xsmall()
                                    .outline()
                                    .icon(if following {
                                        IconName::Square
                                    } else {
                                        IconName::Play
                                    })
                                    .label(if following {
                                        tr(lang, "Stop Following", "停止跟随")
                                    } else {
                                        tr(lang, "Resume Following", "继续跟随")
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if following {
                                            if let Some(selected) = &mut this.remote_views.selected
                                            {
                                                selected.stop.cancel();
                                                if let Some(logs) = &mut selected.logs {
                                                    logs.following = false;
                                                }
                                            }
                                            cx.notify();
                                        } else {
                                            this.open_container_logs(
                                                engine,
                                                toggle_id.clone(),
                                                toggle_title.clone(),
                                                current_lines,
                                                true,
                                                false,
                                                cx,
                                            );
                                        }
                                    })),
                            )
                            .child(
                                Button::new("remote-logs-more")
                                    .flex_1()
                                    .xsmall()
                                    .outline()
                                    .icon(IconName::Plus)
                                    .disabled(next_lines.is_none())
                                    .label(match next_lines {
                                        Some(target) => format!(
                                            "{} ({target})",
                                            tr(lang, "Load More", "加载更多")
                                        ),
                                        None => tr(lang, "Max (2000)", "已达上限").into(),
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(target) = next_lines {
                                            this.open_container_logs(
                                                engine,
                                                id.clone(),
                                                title.clone(),
                                                target,
                                                following,
                                                false,
                                                cx,
                                            );
                                        }
                                    })),
                            ),
                    );
                }
                return Some(block.into_any_element());
            }
        };
        if let Some(environment) = environment {
            let reveal_env = selected.reveal_environment;
            block = block
                .child(
                    div()
                        .text_size(palette.font_micro())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_muted)
                        .child(format!(
                            "{} ({})",
                            tr(lang, "Environment", "环境变量"),
                            environment.len()
                        )),
                )
                .child(
                    v_flex()
                        .id("remote-env-scroll")
                        .w_full()
                        .min_w_0()
                        .max_h(px(220.0))
                        .overflow_y_scroll()
                        .overflow_x_scroll()
                        .p(px(6.0))
                        .rounded(palette.radius_control())
                        .bg(code_bg)
                        .gap(px(3.0))
                        .when(environment.is_empty(), |box_el| {
                            box_el.child(
                                div()
                                    .text_size(palette.font_micro())
                                    .text_color(palette.text_muted)
                                    .child(tr(lang, "(none)", "（无环境变量）")),
                            )
                        })
                        .children(environment.iter().enumerate().map(|(ix, line)| {
                            let text = if reveal_env {
                                line.clone()
                            } else {
                                format!(
                                    "{}=••••",
                                    line.split_once('=').map_or(line.as_str(), |(name, _)| name)
                                )
                            };
                            let copy_line = text.clone();
                            div()
                                .id(("remote-env-row", ix))
                                .px(px(4.0))
                                .py(px(2.0))
                                .rounded(palette.radius_badge())
                                .cursor_pointer()
                                .hover(|el| el.bg(palette.hover))
                                .whitespace_nowrap()
                                .font_family(crate::actions::ui_mono_font())
                                .text_size(palette.font_micro())
                                .text_color(palette.text_secondary)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if reveal_env {
                                        this.copy_remote_text(copy_line.clone(), cx);
                                    } else {
                                        this.toast_message = Some(
                                            tr(
                                                this.lang(),
                                                "Reveal environment values before copying",
                                                "请先显示环境变量明文再复制",
                                            )
                                            .into(),
                                        );
                                        cx.notify();
                                    }
                                }))
                                .child(text)
                        })),
                )
                .child(
                    h_flex()
                        .w_full()
                        .pt(px(2.0))
                        .border_t_1()
                        .border_color(palette.border_hairline)
                        .child(
                            Button::new("remote-environment")
                                .w_full()
                                .xsmall()
                                .outline()
                                .icon(if selected.reveal_environment {
                                    IconName::EyeOff
                                } else {
                                    IconName::Eye
                                })
                                .label(if selected.reveal_environment {
                                    tr(lang, "Hide environment values", "隐藏数值")
                                } else {
                                    tr(lang, "Reveal environment values", "显示数值")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(selected) = &mut this.remote_views.selected {
                                        selected.reveal_environment = !selected.reveal_environment;
                                    }
                                    cx.notify();
                                })),
                        ),
                );
        } else {
            block = block.child(
                div()
                    .text_size(palette.font_micro())
                    .text_color(palette.text_muted)
                    .child(tr(
                        lang,
                        "Environment unavailable for this SSH user.",
                        "当前 SSH 用户无法读取该进程的环境变量。",
                    )),
            );
        }
        Some(block.into_any_element())
    }

    pub(super) fn render_remote_confirmation(
        &self,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(pending) = &self.remote_views.pending else {
            return div().into_any_element();
        };
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let (verb, dangerous, confirm_prompt) = match pending.kind {
            ActionKind::Container(_, _, verb) => {
                let label = tr(lang, verb.label(), verb.label_zh());
                let prompt = if tr(lang, "en", "zh") == "zh" {
                    format!("确认要对「{}」执行「{}」操作吗？", pending.title, label)
                } else {
                    format!("Are you sure you want to {} \"{}\"?", label, pending.title)
                };
                (
                    label,
                    matches!(
                        verb,
                        ContainerAction::Stop
                            | ContainerAction::Restart
                            | ContainerAction::Remove
                            | ContainerAction::Prune
                            | ContainerAction::PruneBuildCache
                    ),
                    prompt,
                )
            }
            ActionKind::Signal(ref process, _, signal) => (
                signal.label(),
                process.critical() || matches!(signal, Signal::Kill),
                if tr(lang, "en", "zh") == "zh" {
                    format!(
                        "确认要向「{}」发送 {} 信号吗？",
                        pending.title,
                        signal.label()
                    )
                } else {
                    format!("Send {} to \"{}\"?", signal.label(), pending.title)
                },
            ),
        };
        let host = self
            .registry
            .get(pending.session)
            .map(|handle| {
                let meta = handle.metadata();
                meta.destination
                    .map_or(meta.title, |destination| destination.address)
            })
            .unwrap_or_default();
        let heading = v_flex()
            .gap_1()
            .child(modal_header_title(verb, &palette))
            .child(
                div()
                    .font_family(crate::actions::ui_mono_font())
                    .text_size(palette.font_caption())
                    .text_color(palette.text_muted)
                    .child(host),
            );
        let body = v_flex()
            .gap_2()
            .child(
                div()
                    .text_size(palette.font_body())
                    .text_color(palette.text_primary)
                    .child(confirm_prompt),
            )
            .when(!pending.target.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(palette.font_caption())
                        .font_family(crate::actions::ui_mono_font())
                        .text_color(palette.text_muted)
                        .child(pending.target.clone()),
                )
            })
            .when(dangerous, |el| {
                el.child(
                    div()
                        .text_size(palette.font_caption())
                        .text_color(palette.danger_fg)
                        .child(tr(
                            lang,
                            "This operation can interrupt services or remove data.",
                            "此操作可能中断服务或删除数据。",
                        )),
                )
            });
        let confirm_btn = {
            let btn = Button::new("remote-action-apply")
                .small()
                .label(tr(lang, "Confirm", "确认"))
                .on_click(cx.listener(|this, _, window, cx| this.run_remote_action(window, cx)));
            if dangerous {
                btn.danger()
            } else {
                btn.primary()
            }
        };
        let actions = h_flex()
            .justify_end()
            .gap_2()
            .child(
                Button::new("remote-action-cancel")
                    .ghost()
                    .small()
                    .label(tr(lang, "Cancel", "取消"))
                    .on_click(cx.listener(|this, _, window, cx| this.dismiss_modal(window, cx))),
            )
            .child(confirm_btn);
        modal_shell(
            "remote-action-confirmation",
            px(420.),
            viewport,
            &palette,
            heading,
            body,
            Some(actions.into_any_element()),
        )
        .into_any_element()
    }

    pub(super) fn render_accelerators(
        &self,
        devices: &[Accelerator],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if devices.is_empty() {
            return div().into_any_element();
        }
        let lang = self.lang();
        let palette = UiSemanticPalette::current(cx);
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.0))
            .children(devices.iter().map(|device| {
                let kind = match device.kind {
                    pipit_remote_ops::AcceleratorKind::Nvidia => "GPU",
                    pipit_remote_ops::AcceleratorKind::Ascend => "NPU",
                };
                let reading = |value: Option<f32>, unit: &str| {
                    value.map_or("—".into(), |value| format!("{value:.1}{unit}"))
                };
                let mem = device
                    .memory_used_mib
                    .zip(device.memory_total_mib)
                    .map_or("—".into(), |(a, b)| format!("{a}/{b} MiB"));
                surface_card(&palette)
                    .w_full()
                    .min_w_0()
                    .p(px(SPACE_2))
                    .gap(px(4.0))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.font_caption())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(format!("{kind} {} · {}", device.id, device.model)),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .font_family(crate::actions::ui_mono_font())
                            .text_size(palette.font_micro())
                            .text_color(palette.text_secondary)
                            .child(format!(
                                "{} {mem} · {} · {} · {}",
                                tr(lang, "VRAM", "显存"),
                                reading(device.utilization, "%"),
                                reading(device.temperature, "°C"),
                                reading(device.watts, "W")
                            )),
                    )
            }))
            .into_any_element()
    }
}

/// Compact sidebar card row with hairline border.
fn ops_row(palette: &UiSemanticPalette) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .p(px(8.0))
        .gap(px(4.0))
        .rounded(palette.radius_control())
        .bg(palette.bg_2)
        .border_1()
        .border_color(palette.border_subtle)
}

/// Map a container lifecycle state to a localized semantic chip label and tone.
fn container_state(state: &str, lang: pipit_core::ResolvedLanguage) -> (&'static str, StatusChip) {
    match state.trim().to_ascii_lowercase().as_str() {
        "running" | "up" => (tr(lang, "Running", "运行中"), StatusChip::Ok),
        "exited" | "stopped" | "created" => (tr(lang, "Stopped", "已停止"), StatusChip::Neutral),
        "restarting" | "starting" => (tr(lang, "Restarting", "重启中"), StatusChip::Warn),
        "paused" => (tr(lang, "Paused", "已暂停"), StatusChip::Warn),
        "dead" | "removing" => (tr(lang, "Dead", "异常"), StatusChip::Error),
        _ => (tr(lang, "Unknown", "未知"), StatusChip::Neutral),
    }
}

#[cfg(test)]
mod tests {
    use super::{AppShell, RightRailTool};
    use gpui_kit::{AppContext, TestAppContext, WindowOptions};
    use gpui_kit::test::TestWindowExt;
    use parking_lot::RwLock;
    use pipit_core::{SessionRegistry, SettingsStore};
    use pipit_vault::VaultService;
    use std::sync::Arc;

    #[gpui_kit::test]
    fn switching_remote_tools_clears_the_filter_before_the_next_frame(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| AppShell::new(
                    Arc::new(SessionRegistry::new()),
                    Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap()),
                    Arc::new(SettingsStore::open(directory.path().join("settings.json"))),
                    Arc::new(RwLock::new(crate::themes::ThemeRegistry::new())),
                    runtime.handle().clone(), window, cx,
                ))
            }).unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.remote_views.filter.update(cx, |input, cx| input.set_value("nginx", window, cx));
                shell.toggle_right_tool(Some(RightRailTool::Containers), cx);
            });
            window.render_frame(cx);
            assert!(shell.read(cx).remote_views.filter.read(cx).value().is_empty());
            shell.update(cx, |shell, cx| {
                shell.remote_views.filter.update(cx, |input, cx| input.set_value("redis", window, cx));
                shell.toggle_right_tool(Some(RightRailTool::Processes), cx);
            });
            window.render_frame(cx);
            assert!(shell.read(cx).remote_views.filter.read(cx).value().is_empty());
            window.remove_window();
        }).unwrap();
    }
}
