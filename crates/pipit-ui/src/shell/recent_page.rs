//! Cross-host connection timeline and isolated local history reading.
use super::home_page::HomeGroupFilter;
use super::{ActiveWorkspaceView, AppShell};
use crate::actions::ui_mono_font;
use crate::i18n::tr;
use crate::ui_theme::UiSemanticPalette;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::{Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use pipit_core::command_history::CommandEvent;
use pipit_core::session_history::{
    HistorySessionSummary, RecordingAvailability, TimelineEntry, TimelineFilter, TimelineGroup,
    TimelineState, TimelineStatusFilter, destination_fingerprint, exact_running_attempt,
    project_timeline,
};
use pipit_core::{SessionId, SessionState, VaultStatus};
use pipit_terminal::{RecordedSegment, RecordingPlayer, SessionRecordingIndex, TerminalSession};
use pipit_terminal_gpui::TerminalView;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

pub(super) struct RecentPage {
    pub filter: TimelineFilter,
    pub search: Entity<InputState>,
    #[allow(dead_code)]
    pub scroll: UniformListScrollHandle,
    pub host_picker: bool,
    pub recordings: Vec<SessionRecordingIndex>,
    pub automatic_attempts: HashSet<Uuid>,
    pub reading: Option<HistoryReading>,
    pub request_generation: u64,
    pub seek_task: Option<Task<()>>,
    pub removed_attempts: HashSet<Uuid>,
    pub command_directory_open: bool,
    pub reported_errors: HashSet<String>,
    _search_subscription: Subscription,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ThemeRegistry;
    use gpui_kit::test::TestWindowExt;
    use parking_lot::{Mutex, RwLock};
    use pipit_core::{
        CoreResult, HostProfile, ProtocolConfig, SessionDestination, SessionRegistry,
        SettingsStore, SshHostConfig, TerminalSize, TerminalTransport, TransportOutput,
        VaultRecordMeta,
    };
    use pipit_vault::VaultService;
    use std::prelude::rust_2024::test;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    struct MockTransport {
        writes: Mutex<Vec<Vec<u8>>>,
        closed: AtomicBool,
    }
    impl TerminalTransport for MockTransport {
        fn write(&self, bytes: &[u8]) -> CoreResult<()> {
            self.writes.lock().push(bytes.to_vec());
            Ok(())
        }
        fn resize(&self, _: TerminalSize) -> CoreResult<()> {
            Ok(())
        }
        fn take_output_rx(&self) -> Option<tokio::sync::mpsc::Receiver<TransportOutput>> {
            None
        }
        fn close(&self) -> CoreResult<()> {
            self.closed.store(true, Ordering::Release);
            Ok(())
        }
        fn protocol_label(&self) -> &'static str {
            "SSH"
        }
    }
    fn connect_mock(
        shell: &mut AppShell,
        host: &HostProfile,
        window: &mut Window,
        cx: &mut Context<AppShell>,
        calls: &AtomicUsize,
        transport: Arc<MockTransport>,
    ) {
        calls.fetch_add(1, Ordering::SeqCst);
        shell.mount_terminal_transport(
            host.name.clone(),
            None,
            Some(SessionDestination {
                host_profile_id: Some(host.meta.id),
                address: host.connection_address(),
                temporary_ssh: false,
            }),
            transport,
            TerminalSize::new(40, 4),
            None,
            window,
            cx,
        );
    }
    #[gpui_kit::test]
    fn history_reconnect_checks_identity_and_preserves_offline_context(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("fixture").unwrap();
        let host = vault
            .save_host(HostProfile {
                meta: VaultRecordMeta::new(Uuid::nil()),
                name: "same name".into(),
                group_id: None,
                tags: Vec::new(),
                protocol: ProtocolConfig::Ssh(SshHostConfig::new("fixture.invalid", 22, "alice")),
                notes: None,
                appearance: Default::default(),
            })
            .unwrap();
        let attempt = Uuid::new_v4();
        let now = pipit_core::now_ms().max(0) as u64;
        std::fs::write(directory.path().join("connections.json"),serde_json::to_vec(&serde_json::json!({"version":1,"entries":[{"event_id":attempt,"generation":1,"session":SessionId::new(),"profile":host.meta.id,"title":host.name,"protocol":"SSH","start_ms":now-1000,"end_ms":now,"elapsed_ms":1000,"outcome":"ended","failure_stage":null,"destination_fingerprint":destination_fingerprint("SSH",&host.connection_address())}]})).unwrap()).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| settings.reduce_motion = true)
            .unwrap();
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(1280.), px(800.)),
                        cx,
                    ))),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    cx.new(|cx| {
                        AppShell::new(
                            Arc::new(SessionRegistry::new()),
                            vault.clone(),
                            settings,
                            Arc::new(RwLock::new(ThemeRegistry::new())),
                            runtime.handle().clone(),
                            window,
                            cx,
                        )
                    })
                },
            )
            .unwrap()
        });
        let calls = AtomicUsize::new(0);
        let first = Arc::new(MockTransport::default());
        let retry = Arc::new(MockTransport::default());
        let offline = Arc::new(pipit_terminal::TerminalEngine::new_offline(
            TerminalSize::new(40, 4),
            100,
            Default::default(),
        ));
        offline.feed_bytes(b"HISTORICAL OUTPUT\r\n");
        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.active_view = ActiveWorkspaceView::HostsHome;
                shell.home_group_filter = HomeGroupFilter::Recent;
                let row = shell
                    .recent_timeline()
                    .into_iter()
                    .flat_map(|group| group.entries)
                    .find(|row| row.attempt.id == attempt)
                    .unwrap();
                shell.open_timeline_entry(row, window, cx);
                let reading = shell.recent_page.reading.as_mut().unwrap();
                reading.view = Some(
                    cx.new(|cx| TerminalView::new_offline(offline.clone(), &shell.settings, cx)),
                );
                reading.position_secs = 9.;
                reading.total_secs = 20.;
                assert!(shell.registry.list().is_empty());
                assert_eq!(calls.load(Ordering::SeqCst), 0);
                let mut changed = host.clone();
                changed.protocol =
                    ProtocolConfig::Ssh(SshHostConfig::new("changed.invalid", 22, "alice"));
                vault.save_host(changed).unwrap();
                shell.reconnect_history_with(window, cx, |shell, host, window, cx| {
                    connect_mock(shell, host, window, cx, &calls, first.clone())
                });
                assert_eq!(calls.load(Ordering::SeqCst), 0);
                let mut changed_protocol = host.clone();
                changed_protocol.protocol = ProtocolConfig::Rdp(pipit_core::RdpConfig {
                    hostname: "fixture.invalid".into(),
                    port: 22,
                    username: "alice".into(),
                    domain: None,
                    password: None,
                    enable_nla: true,
                    scaling_mode: Default::default(),
                    via_ssh_jump: None,
                });
                vault.save_host(changed_protocol).unwrap();
                shell.reconnect_history_with(window, cx, |shell, host, window, cx| {
                    connect_mock(shell, host, window, cx, &calls, first.clone())
                });
                assert_eq!(calls.load(Ordering::SeqCst), 0);
                vault.save_host(host.clone()).unwrap();
                shell.reconnect_history_with(window, cx, |shell, host, window, cx| {
                    connect_mock(shell, host, window, cx, &calls, first.clone())
                });
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                // Reconnect switches directly into the new SSH terminal tab and closes history reading.
                assert!(shell.recent_page.reading.is_none());
                let id = shell.active_session.unwrap();
                assert_eq!(shell.active_view, ActiveWorkspaceView::Session(id));
                let terminal = shell
                    .registry
                    .get(id)
                    .unwrap()
                    .runtime_as::<TerminalSession>()
                    .unwrap();
                assert!(!Arc::ptr_eq(&offline, terminal.engine()));
                // History prefill is local-only: never written to the remote transport.
                assert!(first.writes.lock().is_empty());
                let visible: String = terminal
                    .engine()
                    .snapshot(true)
                    .cells
                    .iter()
                    .map(|row| {
                        row.iter()
                            .filter(|cell| !cell.flags.wide_char_spacer)
                            .map(|cell| cell.c)
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    visible.contains("Previous session ended")
                        || visible.contains("历史会话已结束"),
                    "new terminal should show the local history divider, got: {visible}"
                );
                // Closing the new session returns cleanly to hosts/recent view.
                shell.close_session_tab(id, window, cx);
                assert!(first.closed.load(Ordering::Acquire));
                let _ = retry;
                cx.notify();
            })
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            shell.update(cx, |shell, cx| {
                shell.home_group_filter = HomeGroupFilter::Recent;
                assert_eq!(shell.active_view, ActiveWorkspaceView::HostsHome);
                assert_eq!(shell.home_group_filter, HomeGroupFilter::Recent);
                assert!(shell.recent_page.reading.is_none());
                assert_eq!(shell.registry.list().len(), 0);
                let row = shell
                    .recent_timeline()
                    .into_iter()
                    .flat_map(|group| group.entries)
                    .find(|row| row.attempt.id == attempt)
                    .unwrap();
                shell.open_timeline_entry(row, window, cx);
                vault.delete_host(host.meta.id).unwrap();
                shell.reconnect_history_with(window, cx, |shell, host, window, cx| {
                    connect_mock(
                        shell,
                        host,
                        window,
                        cx,
                        &calls,
                        Arc::new(MockTransport::default()),
                    )
                });
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                assert!(shell.recent_page.reading.is_some());
                assert!(offline.recent_text(20).contains("HISTORICAL OUTPUT"));
                shell.close_workspace_sessions();
            });
            window.remove_window();
        })
        .unwrap();
        cx.run_until_parked();
    }
}
pub(super) struct HistoryReading {
    pub row: TimelineEntry,
    pub commands: Vec<CommandEvent>,
    pub index: Option<SessionRecordingIndex>,
    pub expected_destination: Option<String>,
    pub selected_segment: Option<Uuid>,
    pub player: Option<Arc<RecordingPlayer>>,
    pub view: Option<Entity<TerminalView>>,
    pub position_secs: f64,
    pub page_end_secs: Option<f64>,
    pub total_secs: f64,
    pub playing: bool,
    pub playback_mode: bool,
    pub speed: f64,
    pub slider: Entity<SliderState>,
    pub loading: bool,
    pub error: Option<String>,
    pub reconnected: Option<SessionId>,
    pub return_view: Option<ActiveWorkspaceView>,
    pub selected_command: Option<usize>,
    _slider_subscription: Subscription,
}
impl RecentPage {
    pub fn new(window: &mut Window, cx: &mut Context<AppShell>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索主机、地址或已保存命令 / Search history")
        });
        let subscription = cx.subscribe(&search, |shell, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                shell.recent_page.filter.query =
                    shell.recent_page.search.read(cx).value().to_string();
                shell.recent_page.host_picker = false;
                cx.notify();
            }
        });
        Self {
            filter: TimelineFilter::default(),
            search,
            scroll: UniformListScrollHandle::new(),
            host_picker: false,
            recordings: Vec::new(),
            automatic_attempts: HashSet::new(),
            reading: None,
            request_generation: 0,
            seek_task: None,
            removed_attempts: HashSet::new(),
            command_directory_open: false,
            reported_errors: HashSet::new(),
            _search_subscription: subscription,
        }
    }
    pub fn lock(&mut self, window: &mut Window, cx: &mut Context<AppShell>) {
        self.request_generation = self.request_generation.wrapping_add(1);
        self.seek_task = None;
        self.reading = None;
        self.recordings.clear();
        self.filter = TimelineFilter::default();
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
    }
}
fn local_date(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms.try_into().unwrap_or(i64::MAX))
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}
fn local_time(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms.try_into().unwrap_or(i64::MAX))
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}
impl AppShell {
    pub(super) fn recent_page_visible(&self) -> bool {
        self.workspace_ui_unlocked()
            && self.is_hosts_inventory()
            && self.home_group_filter == HomeGroupFilter::Recent
    }
    pub(super) fn recent_timeline(&self) -> Vec<TimelineGroup> {
        if !self.workspace_ui_unlocked() {
            return Vec::new();
        }
        let hosts: HashMap<_, _> = self
            .vault
            .list_hosts()
            .unwrap_or_default()
            .into_iter()
            .map(|host| (host.meta.id, host))
            .collect();
        let history = self.local_history.snapshot();
        let mut events_by_attempt: HashMap<Uuid, Vec<&CommandEvent>> = HashMap::new();
        for event in history
            .as_ref()
            .map_or(&[][..], |snapshot| snapshot.events())
        {
            events_by_attempt
                .entry(event.id.attempt_id)
                .or_default()
                .push(event);
        }
        let mut entries = self.activity.timeline_entries();
        let mut recordings: HashMap<_, _> = self
            .recent_page
            .recordings
            .iter()
            .map(|index| (index.attempt.id, index.clone()))
            .collect();
        for terminal in self
            .registry
            .list()
            .into_iter()
            .filter_map(|meta| self.registry.get(meta.id))
            .filter_map(|handle| handle.runtime_as::<TerminalSession>())
        {
            if let Some(index) = terminal.recording_index() {
                recordings.insert(index.attempt.id, index);
            }
        }
        let mut summaries = Vec::new();
        for index in recordings.values() {
            summaries.push((
                HistorySessionSummary {
                    attempt: index.attempt,
                    session: index.session,
                    title: index.title.clone(),
                    protocol: index.protocol.clone(),
                    start_ms: index.start_ms,
                    destination_fingerprint: index.destination_fingerprint.clone(),
                },
                index.host_id,
            ));
        }
        for events in events_by_attempt.values() {
            if let Some(event) = events.first() {
                if let Some(summary) = &event.session_summary {
                    summaries.push((summary.clone(), Some(event.scope.host_id)));
                }
            }
        }
        let mut seen: HashSet<_> = entries.iter().map(|entry| entry.attempt.id).collect();
        for (summary, host_id) in summaries {
            if seen.insert(summary.attempt.id) {
                entries.push(TimelineEntry {
                    attempt: summary.attempt,
                    session: summary.session,
                    host_id,
                    title: summary.title,
                    protocol: summary.protocol,
                    start_ms: summary.start_ms,
                    address: String::new(),
                    end_ms: None,
                    elapsed_ms: None,
                    state: TimelineState::Ended,
                    recording: RecordingAvailability::None,
                    commands: Vec::new(),
                });
            }
        }
        for entry in &mut entries {
            if let Some(host) = entry.host_id.and_then(|id| hosts.get(&id)) {
                entry.title = host.name.clone();
                let current = destination_fingerprint(&entry.protocol, &host.connection_address());
                let saved = self
                    .activity
                    .destination_fingerprint(entry.attempt.id)
                    .or_else(|| {
                        recordings
                            .get(&entry.attempt.id)
                            .and_then(|index| index.destination_fingerprint.clone())
                    });
                if saved.as_ref().is_none_or(|saved| *saved == current) {
                    entry.address = host.connection_address();
                }
            }
            if let Some(index) = recordings.get(&entry.attempt.id) {
                entry.recording = if index.segments.is_empty() {
                    RecordingAvailability::None
                } else if index.segments.iter().all(|segment| segment.missing) {
                    RecordingAvailability::Missing
                } else if index.is_partial() || index.segments.iter().any(|segment| segment.missing)
                {
                    RecordingAvailability::Partial
                } else {
                    RecordingAvailability::Complete
                };
            }
            entry.commands = events_by_attempt
                .get(&entry.attempt.id)
                .map(|events| {
                    events
                        .iter()
                        .map(|event| event.command.expose().to_owned())
                        .collect()
                })
                .unwrap_or_default();
        }
        entries.retain(|entry| {
            !self
                .recent_page
                .removed_attempts
                .contains(&entry.attempt.id)
                && !history
                    .as_ref()
                    .is_some_and(|history| history.session_removed(entry.attempt.id))
        });
        project_timeline(entries, &self.recent_page.filter, true, local_date)
    }
    fn clear_recent_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recent_page.filter = TimelineFilter::default();
        self.recent_page
            .search
            .update(cx, |search, cx| search.set_value("", window, cx));
        cx.notify();
    }
    pub(super) fn render_recent_page(
        &self,
        available: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let narrow = available < px(700.);
        if !self.workspace_ui_unlocked() {
            return v_flex()
                .id("recent-page")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .child(self.render_vault_gate(self.displayed_vault_status(), cx))
                .test_support()
                .into_any_element();
        }
        if let Some(reading) = &self.recent_page.reading {
            return self.render_history_reading(reading, available, cx);
        }
        let groups = self.recent_timeline();
        let count = groups
            .iter()
            .map(|group| group.entries.len())
            .sum::<usize>();
        let unique_hosts: HashSet<&str> = groups
            .iter()
            .flat_map(|group| group.entries.iter())
            .map(|entry| {
                if !entry.address.is_empty() {
                    entry.address.as_str()
                } else {
                    entry.title.as_str()
                }
            })
            .collect();
        let host_count = unique_hosts.len();
        let host_name = self
            .recent_page
            .filter
            .host_id
            .and_then(|id| self.vault.get_host(id).ok())
            .map(|host| host.name)
            .unwrap_or_else(|| tr(lang, "All hosts", "全部主机").into());

        // Left segmented status tabs (matching prototype `.seg`)
        let mut seg = h_flex().gap(px(2.)).items_center();
        for (status, label) in [
            (
                TimelineStatusFilter::All,
                tr(lang, "All sessions", "全部会话"),
            ),
            (
                TimelineStatusFilter::Recorded,
                tr(lang, "Recorded", "有录像"),
            ),
            (TimelineStatusFilter::Active, tr(lang, "Ongoing", "进行中")),
        ] {
            let active = self.recent_page.filter.status == status;
            seg = seg.child(
                div()
                    .id(SharedString::from(format!("recent-filter-{status:?}")))
                    .cursor_pointer()
                    .px(px(12.))
                    .py(px(6.))
                    .rounded(palette.radius_control())
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .whitespace_nowrap()
                    .bg(if active {
                        palette.accent_soft
                    } else {
                        Hsla::transparent_black()
                    })
                    .text_color(if active {
                        palette.accent
                    } else {
                        palette.text_muted
                    })
                    .hover(|s| {
                        if active {
                            s
                        } else {
                            s.text_color(palette.text_primary)
                        }
                    })
                    .on_click(cx.listener(move |shell, _, _, cx| {
                        shell.recent_page.filter.status = status;
                        cx.notify();
                    }))
                    .child(label)
                    .test_support(),
            );
        }

        let mut filters = h_flex()
            .w_full()
            .min_w_0()
            .gap(px(9.))
            .flex_wrap()
            .items_center()
            .child(seg)
            .when(!narrow, |row| row.child(div().flex_1()))
            .child(
                h_flex()
                    .w(px(if narrow { 180. } else { 260. }))
                    .min_w(px(140.))
                    .h(palette.style.omnibox_h())
                    .px(px(10.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(palette.radius_control())
                    .bg(palette.card)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(
                        Icon::new(IconName::Search)
                            .size(px(14.))
                            .text_color(palette.text_muted),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.recent_page.search)
                                .small()
                                .appearance(false),
                        ),
                    ),
            )
            .child(
                Button::new("recent-host-filter")
                    .outline()
                    .small()
                    .icon(Icon::new(LucideIcon::Server).size(px(13.)))
                    .label(host_name)
                    .on_click(cx.listener(|shell, _, _, cx| {
                        shell.recent_page.host_picker = !shell.recent_page.host_picker;
                        cx.notify();
                    })),
            );
        if !self.recent_page.filter.is_empty() {
            filters = filters.child(
                Button::new("recent-clear-filters")
                    .ghost()
                    .small()
                    .label(tr(lang, "Clear", "清除筛选"))
                    .on_click(
                        cx.listener(|shell, _, window, cx| shell.clear_recent_filters(window, cx)),
                    ),
            );
        }

        let subtitle = if lang.is_zh() {
            format!("{count} 次会话 · {host_count} 台主机")
        } else {
            format!("{count} sessions · {host_count} hosts")
        };

        let pad_x = palette.style.page_pad(narrow);
        let header = v_flex()
            .w_full()
            .flex_shrink_0()
            .min_w_0()
            .px(px(pad_x))
            .pt(px(if narrow { 16. } else { 24. }))
            .pb(px(18.))
            .gap(palette.style.section_gap())
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_baseline()
                    .gap(px(14.))
                    .child(
                        div()
                            .text_size(palette.font_page_title())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(lang, "Recent Connections", "最近连接")),
                    )
                    .child(
                        div()
                            .text_size(palette.font_item())
                            .text_color(palette.text_muted)
                            .child(subtitle),
                    ),
            )
            .child(filters);

        let mut page = v_flex()
            .id("recent-page")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .bg(palette.canvas)
            .child(header);
        if self.recent_page.host_picker {
            let mut hosts = self.vault.list_hosts().unwrap_or_default();
            hosts.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.meta.id.cmp(&b.meta.id)));
            let mut picker = h_flex()
                .id("recent-host-picker")
                .px(px(if narrow { 16. } else { 34. }))
                .pb(px(12.))
                .gap(px(6.))
                .flex_wrap()
                .child(
                    Button::new("recent-host-all")
                        .outline()
                        .xsmall()
                        .label(tr(lang, "All hosts", "全部主机"))
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.recent_page.filter.host_id = None;
                            shell.recent_page.host_picker = false;
                            cx.notify();
                        })),
                );
            for host in hosts {
                let id = host.meta.id;
                let label = format!("{} · {}", host.name, host.connection_address());
                picker = picker.child(
                    Button::new(SharedString::from(format!("recent-host-{id}")))
                        .ghost()
                        .xsmall()
                        .label(label)
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.recent_page.filter.host_id = Some(id);
                            shell.recent_page.host_picker = false;
                            cx.notify();
                        })),
                );
            }
            page = page.child(picker);
        }
        if count == 0 {
            page = page.child(
                v_flex()
                    .id("recent-empty-state")
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .text_color(palette.text_muted)
                    .child(
                        Icon::new(IconName::Search)
                            .size(px(24.))
                            .text_color(palette.text_faint),
                    )
                    .child(tr(lang, "No matching sessions", "没有符合条件的会话"))
                    .child(
                        Button::new("recent-empty-clear")
                            .outline()
                            .small()
                            .label(tr(lang, "Clear filters", "清除筛选"))
                            .on_click(cx.listener(|shell, _, window, cx| {
                                shell.clear_recent_filters(window, cx)
                            })),
                    )
                    .test_support(),
            );
        } else {
            let mut list = v_flex()
                .id("recent-timeline-list")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .px(px(if narrow { 16. } else { 34. }))
                .pb(px(32.));
            for group in &groups {
                let day_label = format_timeline_day_label(&group.date, lang);
                list = list.child(
                    h_flex()
                        .w_full()
                        .pt(px(14.))
                        .pb(px(8.))
                        .gap(px(10.))
                        .items_center()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(day_label),
                        )
                        .when(
                            group.date != format_timeline_day_label(&group.date, lang),
                            |row| {
                                row.child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.text_muted)
                                        .child(group.date.clone()),
                                )
                            },
                        )
                        .child(div().h(px(1.)).flex_1().bg(palette.border_hairline)),
                );
                let total = group.entries.len();
                for (idx, row) in group.entries.iter().enumerate() {
                    list = list.child(self.render_timeline_row(
                        row,
                        idx == 0,
                        idx + 1 == total,
                        narrow,
                        cx,
                    ));
                }
            }
            page = page.child(list);
        }
        if let Some(error) = self.local_history.last_error() {
            page = page.child(
                div()
                    .px(px(20.))
                    .pb(px(8.))
                    .text_xs()
                    .text_color(palette.danger_fg)
                    .child(error),
            );
        }
        page.test_support().into_any_element()
    }

    fn render_timeline_row(
        &self,
        row: &TimelineEntry,
        is_first: bool,
        is_last: bool,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let id = row.attempt.id;
        let open_row = row.clone();
        let card_row = row.clone();
        let play_row = row.clone();
        let is_live = row.state == TimelineState::Running;
        let is_lost = matches!(
            row.state,
            TimelineState::Disconnected | TimelineState::Failed
        );
        let has_recording = matches!(
            row.recording,
            RecordingAvailability::Complete | RecordingAvailability::Partial
        );
        let state_label = match row.state {
            TimelineState::Connecting => tr(lang, "Connecting", "连接中"),
            TimelineState::Running => tr(lang, "Ongoing", "进行中"),
            TimelineState::Ended => tr(lang, "Ended", "已结束"),
            TimelineState::Disconnected => tr(lang, "Disconnected", "已断线"),
            TimelineState::Failed => tr(lang, "Failed", "失败"),
            TimelineState::Cancelled => tr(lang, "Cancelled", "已取消"),
        };
        let duration_label = format_duration_label(row.elapsed_ms, lang);
        let command_count_label = if row.commands.is_empty() {
            tr(lang, "No commands", "无命令记录").to_owned()
        } else if lang.is_zh() {
            format!("{} 条命令", row.commands.len())
        } else {
            format!("{} cmds", row.commands.len())
        };
        let last_command = row.commands.last().cloned();

        let (tile_color, tile_icon) = match row.protocol.as_str() {
            "SSH" => (palette.accent, LucideIcon::Server),
            "RDP" | "VNC" => (palette.warning_dot, LucideIcon::Monitor),
            _ => (palette.success_dot, LucideIcon::Terminal),
        };

        h_flex()
            .id(SharedString::from(format!("recent-row-{id}")))
            .aria_label(format!(
                "{}, {}, {} {}, {state_label}",
                row.title,
                row.address,
                local_date(row.start_ms),
                local_time(row.start_ms)
            ))
            .w_full()
            .min_w_0()
            .py(px(4.))
            .gap(px(if narrow { 8. } else { 14. }))
            .items_stretch()
            // Time column
            .child(
                div()
                    .w(px(if narrow { 38. } else { 48. }))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_end()
                    .font_family(ui_mono_font())
                    .text_size(px(12.))
                    .text_color(palette.text_secondary)
                    .child(local_time(row.start_ms)),
            )
            // Vertical timeline rail + dot
            .child(
                v_flex()
                    .w(px(12.))
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .child(div().w(px(1.)).flex_1().bg(if is_first {
                        Hsla::transparent_black()
                    } else {
                        palette.border_subtle
                    }))
                    .child(
                        div()
                            .size(px(if is_live { 8. } else { 6. }))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(if is_live {
                                palette.success_dot
                            } else if is_lost {
                                palette.danger_dot
                            } else {
                                palette.border_strong
                            }),
                    )
                    .child(div().w(px(1.)).flex_1().bg(if is_last {
                        Hsla::transparent_black()
                    } else {
                        palette.border_subtle
                    })),
            )
            // Entry card
            .child(
                h_flex()
                    .id(SharedString::from(format!("recent-card-{id}")))
                    .flex_1()
                    .min_w_0()
                    .px(px(if narrow { 12. } else { 16. }))
                    .py(px(13.))
                    .gap(px(if narrow { 10. } else { 14. }))
                    .items_center()
                    .rounded(palette.radius_card())
                    .border_1()
                    .border_color(palette.border_hairline)
                    .bg(palette.card)
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.bg_2).border_color(palette.accent_line))
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        shell.open_timeline_entry(card_row.clone(), window, cx)
                    }))
                    // Host/protocol colored icon tile
                    .when(!narrow, |card| {
                        card.child(
                            div()
                                .size(px(37.))
                                .flex_shrink_0()
                                .rounded(palette.radius_control())
                                .bg(tile_color.opacity(0.12))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(Icon::new(tile_icon).size(px(18.)).text_color(tile_color)),
                        )
                    })
                    // Main info column
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .gap(px(8.))
                                    .items_center()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(14.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.text_primary)
                                            .child(row.title.clone()),
                                    )
                                    .when(is_live, |line| {
                                        line.child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .gap(px(4.))
                                                .px(px(7.))
                                                .py(px(1.))
                                                .rounded(palette.radius_badge())
                                                .bg(palette.success_dot.opacity(0.14))
                                                .items_center()
                                                .child(
                                                    div()
                                                        .size(px(5.))
                                                        .rounded_full()
                                                        .bg(palette.success_dot),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(10.))
                                                        .text_color(palette.success_dot)
                                                        .child(state_label),
                                                ),
                                        )
                                    })
                                    .when(is_lost, |line| {
                                        line.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(7.))
                                                .py(px(1.))
                                                .rounded(palette.radius_badge())
                                                .bg(palette.danger_dot.opacity(0.14))
                                                .text_size(px(10.))
                                                .text_color(palette.danger_fg)
                                                .child(state_label),
                                        )
                                    })
                                    .when(!narrow && !row.address.is_empty(), |line| {
                                        line.child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(ui_mono_font())
                                                .text_size(px(11.))
                                                .text_color(palette.text_muted)
                                                .child(row.address.clone()),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .gap(px(4.))
                                    .font_family(ui_mono_font())
                                    .text_size(px(12.))
                                    .when_some(last_command, |line, cmd| {
                                        line.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(palette.text_faint)
                                                .child("❯"),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(palette.text_secondary)
                                                .child(cmd),
                                        )
                                    })
                                    .when(row.commands.is_empty(), |line| {
                                        line.child(
                                            div().truncate().text_color(palette.text_muted).child(
                                                tr(lang, "Connection record only", "仅连接记录"),
                                            ),
                                        )
                                    }),
                            ),
                    )
                    // Duration + command count stat column
                    .when(!narrow, |card| {
                        card.child(
                            v_flex()
                                .w(px(96.))
                                .flex_shrink_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.text_secondary)
                                        .child(duration_label),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(palette.text_muted)
                                        .child(command_count_label),
                                ),
                        )
                    })
                    // Action buttons column
                    .child(
                        h_flex()
                            .w(px(if narrow { 96. } else { 148. }))
                            .flex_shrink_0()
                            .justify_end()
                            .items_center()
                            .gap(px(6.))
                            .when(!is_live && has_recording, |actions| {
                                actions.child(
                                    Button::new(SharedString::from(format!("recent-play-{id}")))
                                        .ghost()
                                        .small()
                                        .bg(palette.accent_soft)
                                        .text_color(palette.accent)
                                        .label(tr(lang, "Replay", "回放"))
                                        .on_click(cx.listener(move |shell, _, window, cx| {
                                            cx.stop_propagation();
                                            shell.open_timeline_entry_in_mode(
                                                play_row.clone(),
                                                true,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .when(!is_live && !has_recording && !narrow, |actions| {
                                actions.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(palette.text_muted)
                                        .mr(px(4.))
                                        .child(tr(lang, "No cast", "无录像")),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!("recent-open-{id}")))
                                    .small()
                                    .map(|button| {
                                        if is_live {
                                            button.primary()
                                        } else {
                                            button.outline()
                                        }
                                    })
                                    .label(if is_live {
                                        tr(lang, "Enter →", "进入会话")
                                    } else {
                                        tr(lang, "View", "查看")
                                    })
                                    .on_click(cx.listener(move |shell, _, window, cx| {
                                        cx.stop_propagation();
                                        shell.open_timeline_entry(open_row.clone(), window, cx);
                                    })),
                            ),
                    ),
            )
            .test_support()
            .into_any_element()
    }

    pub(super) fn open_timeline_entry(
        &mut self,
        row: TimelineEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_timeline_entry_in_mode(row, false, window, cx);
    }

    pub(super) fn open_timeline_entry_in_mode(
        &mut self,
        row: TimelineEntry,
        playback_mode: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace_ui_unlocked() {
            return;
        }
        if row.state == TimelineState::Running {
            if self
                .activity
                .current_attempt(row.session)
                .is_some_and(|attempt| {
                    exact_running_attempt(
                        &row,
                        row.session,
                        attempt,
                        self.registry
                            .get(row.session)
                            .is_some_and(|handle| handle.metadata().state == SessionState::Running),
                    )
                })
            {
                self.select_session_tab(row.session, window, cx);
                return;
            }
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "This connection ended. Refresh the timeline to read it.",
                    "这次连接已结束，请刷新时间线后查看。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let commands = self
            .local_history
            .snapshot()
            .map(|snapshot| {
                snapshot
                    .events()
                    .iter()
                    .filter(|event| event.id.attempt_id == row.attempt.id)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let index = self
            .recent_page
            .recordings
            .iter()
            .find(|index| index.attempt == row.attempt)
            .cloned()
            .or_else(|| {
                self.registry
                    .get(row.session)
                    .and_then(|handle| handle.runtime_as::<TerminalSession>())
                    .and_then(|terminal| terminal.recording_index())
                    .filter(|index| index.attempt == row.attempt)
            });
        let expected_destination = self
            .activity
            .destination_fingerprint(row.attempt.id)
            .or_else(|| {
                index
                    .as_ref()
                    .and_then(|index| index.destination_fingerprint.clone())
            })
            .or_else(|| {
                self.local_history.snapshot().and_then(|snapshot| {
                    snapshot
                        .events()
                        .iter()
                        .find(|event| event.id.attempt_id == row.attempt.id)
                        .and_then(|event| event.session_summary.as_ref())
                        .and_then(|summary| summary.destination_fingerprint.clone())
                })
            });
        let slider = cx.new(|_| SliderState::new().min(0.).max(100.).step(0.1));
        let subscription = cx.subscribe_in(
            &slider,
            window,
            |shell, _, event: &SliderEvent, window, cx| {
                if let SliderEvent::Change(value) = event {
                    if let Some(reading) = shell.recent_page.reading.as_mut() {
                        reading.playing = false;
                        reading.page_end_secs = None;
                        reading.position_secs =
                            reading.total_secs * f64::from(value.start()) / 100.;
                    }
                    shell.seek_history(window, cx);
                }
            },
        );
        let segment = index
            .as_ref()
            .and_then(|index| index.segments.iter().rev().find(|segment| !segment.missing))
            .cloned();
        self.recent_page.reading = Some(HistoryReading {
            row,
            commands,
            index,
            expected_destination,
            selected_segment: None,
            player: None,
            view: None,
            position_secs: 0.,
            page_end_secs: None,
            total_secs: 0.,
            playing: false,
            playback_mode,
            speed: 1.,
            slider,
            loading: false,
            error: None,
            reconnected: None,
            return_view: None,
            selected_command: None,
            _slider_subscription: subscription,
        });
        if let Some(segment) = segment {
            self.load_history_segment(segment, None, window, cx);
        }
        cx.notify();
    }
    pub(super) fn load_history_segment(
        &mut self,
        segment: RecordedSegment,
        target: Option<f64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = segment.path(&self.recordings_directory.clone()) else {
            return;
        };
        if let Some(reading) = self.recent_page.reading.as_mut() {
            reading.selected_segment = Some(segment.id);
        }
        self.load_history_file(path, target, window, cx);
    }
    fn load_history_file(
        &mut self,
        path: std::path::PathBuf,
        target: Option<f64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reading) = self.recent_page.reading.as_mut() else {
            return;
        };
        reading.loading = true;
        reading.playing = false;
        reading.error = None;
        reading.page_end_secs = None;
        let playback = reading.playback_mode;
        self.recent_page.request_generation = self.recent_page.request_generation.wrapping_add(1);
        let request = self.recent_page.request_generation;
        let attempt = reading.row.attempt;
        let epoch = self.vault.read_epoch();
        let observed = epoch.load(std::sync::atomic::Ordering::Acquire);
        let palette = self.settings.palette.clone();
        self.recent_page.seek_task=Some(cx.spawn_in(window,async move|shell,cx|{
            let loaded=cx.background_executor().spawn(async move {let player=RecordingPlayer::load(&path)?;let total=player.duration_secs();let position=target.unwrap_or(total).clamp(0.,total);let(engine,located)=if !playback&&target.is_some(){player.read_at(position)}else{let engine=player.rebuild_cached(position);engine.scroll_to_bottom();(engine,true)};engine.set_palette(palette);Ok::<_,std::io::Error>((Arc::new(player),engine,position,total,located))}).await;
            let _=shell.update_in(cx,|shell,window,cx|{
                if shell.recent_page.request_generation!=request||epoch.load(std::sync::atomic::Ordering::Acquire)!=observed||shell.vault.status()!=VaultStatus::Unlocked{return;}
                let Some(reading)=shell.recent_page.reading.as_mut().filter(|reading|reading.row.attempt==attempt)else{return;};reading.loading=false;
                match loaded{Ok((player,engine,position,total,located))=>{if player.incomplete{reading.error=Some(tr(shell.settings.language.resolve(),"Recording contains missing or damaged events; only the readable portion is shown.","录像存在缺失或损坏事件，仅展示可读部分。").into());}else if !located{reading.error=Some(tr(shell.settings.language.resolve(),"The command mark is outside retained scrollback; showing a local page near its recorded time.","命令标记已超出当前滚动缓存，正在显示其录像时间附近的一页。").into());}reading.player=Some(player);reading.position_secs=position;reading.total_secs=total;reading.view=Some(cx.new(|cx|TerminalView::new_offline(engine,&shell.settings,cx)));reading.slider.update(cx,|slider,cx|slider.set_value(if total>0.{(position/total*100.)as f32}else{0.},window,cx));},Err(error)=>{reading.player=None;reading.view=None;reading.error=Some(error.to_string());}}cx.notify();
            });
        }));
        cx.notify();
    }
    pub(super) fn open_legacy_recording(
        &mut self,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workspace_ui_unlocked() {
            return;
        }
        let previous = self.active_view;
        let id = Uuid::new_v4();
        let row = TimelineEntry {
            attempt: pipit_core::session_history::ConnectionAttempt { id, generation: 0 },
            session: SessionId::new(),
            host_id: None,
            title: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            protocol: "asciicast v2".into(),
            address: String::new(),
            start_ms: 0,
            end_ms: None,
            elapsed_ms: None,
            state: TimelineState::Ended,
            recording: RecordingAvailability::Complete,
            commands: Vec::new(),
        };
        self.open_timeline_entry(row, window, cx);
        if let Some(reading) = self.recent_page.reading.as_mut() {
            reading.return_view = Some(previous);
        }
        self.active_view = ActiveWorkspaceView::HostsHome;
        self.home_group_filter = HomeGroupFilter::Recent;
        self.load_history_file(path, None, window, cx);
    }
    pub(super) fn seek_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reading) = self.recent_page.reading.as_mut() else {
            return;
        };
        let Some(player) = reading.player.clone() else {
            return;
        };
        let position = reading.position_secs.clamp(0., reading.total_secs);
        let attempt = reading.row.attempt;
        let playback = reading.playback_mode;
        let page_end = reading.page_end_secs;
        reading.loading = true;
        self.recent_page.request_generation = self.recent_page.request_generation.wrapping_add(1);
        let request = self.recent_page.request_generation;
        let epoch = self.vault.read_epoch();
        let observed = epoch.load(std::sync::atomic::Ordering::Acquire);
        let palette = self.settings.palette.clone();
        self.recent_page.seek_task=Some(cx.spawn_in(window,async move|shell,cx|{let rebuilt=cx.background_executor().spawn(async move {let(engine,located)=if playback||page_end.is_some(){let engine=player.rebuild_cached(page_end.unwrap_or(position));engine.scroll_to_bottom();engine.clear_selection();(engine,true)}else{player.read_at(position)};engine.set_palette(palette);(engine,located)}).await;
            let _=shell.update_in(cx,|shell,_,cx|{if shell.recent_page.request_generation!=request||epoch.load(std::sync::atomic::Ordering::Acquire)!=observed||shell.vault.status()!=VaultStatus::Unlocked{return;}let message=(!rebuilt.1).then(||tr(shell.lang(),"The command mark is outside retained scrollback; showing a local page near its recorded time.","命令标记已超出当前滚动缓存，正在显示其录像时间附近的一页。").to_owned());let Some(reading)=shell.recent_page.reading.as_mut().filter(|reading|reading.row.attempt==attempt)else{return;};reading.loading=false;if message.is_some(){reading.error=message;}if let Some(view)=&reading.view{view.update(cx,|view,cx|view.set_offline_engine(rebuilt.0,cx));}cx.notify();});}));
        cx.notify();
    }
    #[allow(dead_code)]
    fn earlier_history_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reading) = self.recent_page.reading.as_mut() else {
            return;
        };
        reading.playing = false;
        if !reading.playback_mode {
            if let Some(engine) = reading
                .view
                .as_ref()
                .and_then(|view| view.read(cx).engine())
            {
                let snapshot = engine.snapshot(false);
                if snapshot.display_offset < snapshot.history_size {
                    engine.scroll_display(i32::from(engine.size().rows));
                    cx.notify();
                    return;
                }
            }
        }
        let Some(player) = &reading.player else {
            return;
        };
        reading.position_secs =
            player.earlier_page_time(reading.page_end_secs.unwrap_or(reading.position_secs));
        reading.page_end_secs = Some(reading.position_secs);
        self.seek_history(window, cx);
    }
    pub(super) fn tick_history_playback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vault.status() != VaultStatus::Unlocked {
            return;
        }
        for error in self
            .registry
            .list()
            .into_iter()
            .filter_map(|metadata| self.registry.get(metadata.id))
            .filter_map(|handle| handle.runtime_as::<TerminalSession>())
            .filter_map(|terminal| terminal.recording_error())
            .chain(self.local_history.last_error())
        {
            if self.recent_page.reported_errors.insert(error.clone()) {
                self.toast_message = Some(error);
                cx.notify();
            }
        }
        let Some(reading) = self.recent_page.reading.as_mut() else {
            return;
        };
        if reading.playing && !reading.loading {
            let prev_pos = reading.position_secs;
            let target_pos = (prev_pos + 0.2 * reading.speed).min(reading.total_secs);
            let mut advanced_in_place = false;
            if let (Some(player), Some(view)) = (reading.player.clone(), reading.view.clone())
                && let Some(engine) = view.read(cx).engine()
            {
                let reached = player.advance_engine(&engine, prev_pos, target_pos);
                engine.scroll_to_bottom();
                reading.position_secs = reached.min(reading.total_secs);
                view.update(cx, |_, cx| cx.notify());
                advanced_in_place = true;
            } else {
                reading.position_secs = target_pos;
            }
            if reading.position_secs >= reading.total_secs {
                reading.playing = false;
            }
            let slider = reading.slider.clone();
            let position = reading.position_secs;
            let total = reading.total_secs;
            slider.update(cx, |slider, cx| {
                slider.set_value(
                    if total > 0. {
                        (position / total * 100.) as f32
                    } else {
                        0.
                    },
                    window,
                    cx,
                )
            });
            if !advanced_in_place {
                self.seek_history(window, cx);
            }
            cx.notify();
        }
    }
    fn render_history_reading(
        &self,
        reading: &HistoryReading,
        available: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        let narrow = available < px(820.);
        let has_playback = reading.view.is_some();
        let play_mode = reading.playback_mode && has_playback;
        let date_meta = if reading.row.address.is_empty() {
            format!(
                "{} {}",
                format_timeline_day_label(&local_date(reading.row.start_ms), lang),
                local_time(reading.row.start_ms)
            )
        } else {
            format!(
                "{}  ·  {} {}",
                reading.row.address,
                format_timeline_day_label(&local_date(reading.row.start_ms), lang),
                local_time(reading.row.start_ms)
            )
        };

        let mut header = h_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .min_h(px(58.))
            .gap(px(12.))
            .px(px(if narrow { 12. } else { 20. }))
            .py(px(12.))
            .items_center()
            .border_b_1()
            .border_color(palette.border_hairline)
            .child(
                Button::new("history-back")
                    .ghost()
                    .small()
                    .bg(palette.bg_2)
                    .icon(IconName::ArrowLeft)
                    .tooltip(tr(lang, "Back to timeline", "返回时间线"))
                    .on_click(cx.listener(|shell, _, window, cx| {
                        shell.recent_page.request_generation += 1;
                        shell.recent_page.seek_task = None;
                        if let Some(previous) = shell
                            .recent_page
                            .reading
                            .as_ref()
                            .and_then(|reading| reading.return_view)
                        {
                            shell.active_view = previous;
                        }
                        shell.recent_page.reading = None;
                        if matches!(shell.active_view, ActiveWorkspaceView::HostsHome) {
                            shell.home_group_filter = HomeGroupFilter::Recent;
                            window.focus(&shell.focus_handle, cx);
                        } else {
                            shell.restore_workspace_focus(window, cx);
                        }
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_primary)
                    .child(reading.row.title.clone()),
            )
            .when(!narrow, |row| {
                row.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(palette.text_muted)
                        .child(date_meta),
                )
            })
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(px(4.))
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(palette.radius_badge())
                    .bg(palette.accent_soft)
                    .items_center()
                    .child(
                        Icon::new(if play_mode {
                            LucideIcon::Play
                        } else {
                            LucideIcon::Eye
                        })
                        .size(px(11.))
                        .text_color(palette.accent),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent)
                            .child(if play_mode {
                                tr(lang, "Replay", "录像回放")
                            } else {
                                tr(lang, "Read-only history", "只读历史")
                            }),
                    ),
            )
            .child(div().flex_1());

        if has_playback {
            header = header.child(
                Button::new("history-playback-mode")
                    .small()
                    .map(|button| {
                        if play_mode {
                            button.outline()
                        } else {
                            button
                                .ghost()
                                .bg(palette.accent_soft)
                                .text_color(palette.accent)
                        }
                    })
                    .label(if play_mode {
                        tr(lang, "Read history", "阅读历史")
                    } else {
                        tr(lang, "Replay", "录像回放")
                    })
                    .on_click(cx.listener(|shell, _, window, cx| {
                        if let Some(reading) = shell.recent_page.reading.as_mut() {
                            reading.playback_mode = !reading.playback_mode;
                            reading.playing = false;
                            reading.page_end_secs = None;
                            if !reading.playback_mode {
                                reading.position_secs = reading.total_secs;
                            }
                        }
                        shell.seek_history(window, cx);
                    })),
            );
        }
        if narrow {
            header = header.child(
                Button::new("history-toggle-command-directory")
                    .outline()
                    .xsmall()
                    .label(format!(
                        "{} ({})",
                        tr(lang, "Commands", "命令目录"),
                        reading.commands.len()
                    ))
                    .on_click(cx.listener(|shell, _, _, cx| {
                        shell.recent_page.command_directory_open =
                            !shell.recent_page.command_directory_open;
                        cx.notify();
                    })),
            );
        }

        let mut content = v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(palette.term_bg);

        if let Some(view) = &reading.view {
            content = content.child(
                div()
                    .id("history-offline-terminal")
                    .flex_1()
                    .min_h(px(100.))
                    .min_w_0()
                    .overflow_x_scroll()
                    .overflow_y_hidden()
                    .child(view.clone())
                    .test_support(),
            );
        } else {
            content = content.child(
                v_flex()
                    .flex_1()
                    .p(px(24.))
                    .gap(px(10.))
                    .text_color(palette.text_secondary)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(lang, "Connection summary", "连接摘要")),
                    )
                    .child(
                        div().text_xs().text_color(palette.text_muted).child(format!(
                            "{} · {} {}",
                            reading.row.protocol,
                            local_date(reading.row.start_ms),
                            local_time(reading.row.start_ms)
                        )),
                    )
                    .child(div().text_xs().text_color(palette.text_muted).child(tr(
                        lang,
                        "No recorded output is available. Saved commands are listed on the right; reading never connects or executes.",
                        "未录制终端输出。已保存命令列在右侧命令目录中，查看不会建立连接或重放命令。",
                    ))),
            );
        }
        if reading.loading && reading.view.is_none() {
            content = content.child(
                div()
                    .px(px(16.))
                    .py(px(6.))
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child(tr(lang, "Loading local history…", "正在加载本机历史…")),
            );
        }
        if let Some(error) = &reading.error {
            content = content.child(
                div()
                    .px(px(16.))
                    .py(px(6.))
                    .text_xs()
                    .text_color(palette.danger_fg)
                    .child(error.clone()),
            );
        }

        let mut directory = v_flex()
            .id("history-command-directory")
            .w(px(280.))
            .h_full()
            .overflow_hidden()
            .min_h_0()
            .flex_shrink_0()
            .bg(palette.sidebar)
            .border_l_1()
            .border_color(palette.border_hairline)
            .child(
                h_flex()
                    .px(px(16.))
                    .pt(px(16.))
                    .pb(px(10.))
                    .gap(px(8.))
                    .items_baseline()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(lang, "Commands", "命令目录")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_muted)
                            .child(reading.commands.len().to_string()),
                    ),
            );
        let mut commands = v_flex()
            .id("history-commands-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(3.))
            .px(px(10.))
            .pb(px(12.));
        for (idx, event) in reading.commands.iter().enumerate() {
            let selected = event.clone();
            let active = reading.selected_command == Some(idx);
            let exit_ok = event.exit_code == Some(0);
            let exit_err = event.exit_code.filter(|code| *code != 0);
            commands = commands.child(
                v_flex()
                    .id(SharedString::from(format!(
                        "history-command-{}-{}",
                        event.id.prompt_generation, event.id.sequence
                    )))
                    .w_full()
                    .p(px(10.))
                    .gap(px(4.))
                    .rounded(palette.radius_control())
                    .cursor_pointer()
                    .bg(if active {
                        palette.accent_soft
                    } else {
                        Hsla::transparent_black()
                    })
                    .hover(|s| if active { s } else { s.bg(palette.bg_2) })
                    .on_click(cx.listener(move |shell, _, window, cx| {
                        if let Some(reading) = shell.recent_page.reading.as_mut() {
                            reading.selected_command = Some(idx);
                        }
                        shell.locate_history_command(&selected, window, cx)
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .font_family(ui_mono_font())
                                    .text_size(px(11.))
                                    .text_color(if active {
                                        palette.accent
                                    } else {
                                        palette.text_muted
                                    })
                                    .child(local_time(event.submitted_ms)),
                            )
                            .when(exit_ok, |row| {
                                row.child(
                                    Icon::new(IconName::Check)
                                        .size(px(12.))
                                        .text_color(palette.success_dot),
                                )
                            })
                            .when_some(exit_err, |row, code| {
                                row.child(
                                    div()
                                        .font_family(ui_mono_font())
                                        .text_size(px(10.))
                                        .text_color(palette.danger_fg)
                                        .child(format!("exit {code}")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .font_family(ui_mono_font())
                            .text_size(px(12.))
                            .text_color(if active {
                                palette.accent
                            } else {
                                palette.text_secondary
                            })
                            .child(event.command.expose().to_owned()),
                    ),
            );
        }
        if reading.commands.is_empty() {
            commands = commands.child(
                div()
                    .px(px(6.))
                    .py(px(12.))
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child(tr(lang, "No confirmed commands", "无已核实命令记录")),
            );
        }
        directory = directory.child(commands);

        let reconnect_allowed = reading
            .row
            .host_id
            .and_then(|id| self.vault.get_host(id).ok())
            .is_some_and(|host| {
                reading
                    .expected_destination
                    .as_ref()
                    .is_some_and(|expected| {
                        *expected
                            == destination_fingerprint(
                                host.protocol.protocol_label(),
                                &host.connection_address(),
                            )
                    })
            });

        // Bottom control bar switches cleanly between playback controls and read-only reconnect bar
        let mut footer = h_flex()
            .w_full()
            .flex_shrink_0()
            .gap(px(10.))
            .items_center()
            .px(px(if narrow { 12. } else { 20. }))
            .py(px(12.))
            .border_t_1()
            .border_color(palette.border_hairline)
            .bg(palette.canvas);

        if play_mode {
            footer = footer
                .child(
                    Button::new("history-play-pause")
                        .ghost()
                        .small()
                        .bg(palette.bg_2)
                        .icon(if reading.playing {
                            LucideIcon::Pause
                        } else {
                            LucideIcon::Play
                        })
                        .tooltip(if reading.playing {
                            tr(lang, "Pause", "暂停")
                        } else {
                            tr(lang, "Play", "播放")
                        })
                        .on_click(cx.listener(|shell, _, window, cx| {
                            if let Some(reading) = shell.recent_page.reading.as_mut() {
                                if reading.position_secs >= reading.total_secs {
                                    reading.position_secs = 0.;
                                }
                                reading.playing = !reading.playing;
                            }
                            shell.seek_history(window, cx);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .font_family(ui_mono_font())
                        .text_size(px(11.))
                        .text_color(palette.text_muted)
                        .child(format_mm_ss(reading.position_secs)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(60.))
                        .child(Slider::new(&reading.slider).horizontal()),
                )
                .child(
                    div()
                        .font_family(ui_mono_font())
                        .text_size(px(11.))
                        .text_color(palette.text_muted)
                        .child(format_mm_ss(reading.total_secs)),
                )
                .child(
                    h_flex()
                        .gap(px(2.))
                        .children([0.5, 1., 2., 4.].into_iter().map(|speed| {
                            let active = (reading.speed - speed).abs() < 0.01;
                            Button::new(SharedString::from(format!("history-speed-{speed}")))
                                .xsmall()
                                .map(|b| {
                                    if active {
                                        b.ghost().bg(palette.accent_soft).text_color(palette.accent)
                                    } else {
                                        b.ghost()
                                    }
                                })
                                .label(format!("{speed}×"))
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    if let Some(reading) = shell.recent_page.reading.as_mut() {
                                        reading.speed = speed;
                                    }
                                    cx.notify();
                                }))
                        })),
                );
        } else {
            footer = footer
                .child(
                    Icon::new(LucideIcon::Lock)
                        .size(px(14.))
                        .text_color(palette.text_muted),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(palette.text_muted)
                        .child(if !reconnect_allowed {
                            tr(
                                lang,
                                "Destination unavailable or changed. Choose a host again.",
                                "目标已删除、变更或无法核对，请重新选择主机连接。",
                            )
                        } else if has_playback {
                            tr(
                                lang,
                                "History is read-only and never replays commands.",
                                "历史内容只读，不会重放命令。",
                            )
                        } else if !reading.commands.is_empty() {
                            tr(
                                lang,
                                "Not recorded; showing saved commands without output.",
                                "未录制，仅显示命令，不含输出。",
                            )
                        } else {
                            tr(lang, "Connection metadata only.", "本次仅保存连接信息。")
                        }),
                )
                .child(
                    Button::new("history-reconnect")
                        .primary()
                        .small()
                        .disabled(
                            !reconnect_allowed
                                || reading.reconnected.is_some_and(|id| {
                                    self.registry
                                        .get(id)
                                        .is_some_and(|handle| handle.metadata().state.is_active())
                                }),
                        )
                        .label(tr(lang, "Reconnect", "重新连接"))
                        .on_click(
                            cx.listener(|shell, _, window, cx| shell.reconnect_history(window, cx)),
                        ),
                );
            if let Some(id) = reading.reconnected {
                footer = footer.child(
                    Button::new("history-reconnect-cancel")
                        .ghost()
                        .small()
                        .label(tr(lang, "Close new session", "关闭新会话"))
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            shell.close_session_tab(id, window, cx);
                            shell.active_view = ActiveWorkspaceView::HostsHome;
                            shell.home_group_filter = HomeGroupFilter::Recent;
                            if let Some(reading) = shell.recent_page.reading.as_mut() {
                                reading.reconnected = None;
                            }
                            cx.notify();
                        })),
                );
            }
        }
        let mut page = v_flex()
            .id("history-reading-page")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .bg(palette.canvas)
            .child(header)
            .child(
                h_flex()
                    .relative()
                    .items_stretch()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(content)
                    .when(!narrow, |body| body.child(directory))
                    .when(narrow && self.recent_page.command_directory_open, |body| {
                        body.child(self.render_narrow_command_directory(reading, cx))
                    }),
            );
        if narrow && !reading.commands.is_empty() {
            page = page.child(
                h_flex()
                    .px(px(12.))
                    .py(px(4.))
                    .gap(px(5.))
                    .flex_wrap()
                    .children(reading.commands.iter().rev().take(3).map(|event| {
                        let selected = event.clone();
                        Button::new(SharedString::from(format!(
                            "history-narrow-command-{}",
                            event.id.prompt_generation
                        )))
                        .ghost()
                        .xsmall()
                        .label(event.command.expose().to_owned())
                        .on_click(cx.listener(
                            move |shell, _, window, cx| {
                                shell.locate_history_command(&selected, window, cx)
                            },
                        ))
                    })),
            );
        }
        if let Some(id) = reading.reconnected {
            page = page.child(
                div()
                    .px(px(16.))
                    .py(px(5.))
                    .text_xs()
                    .text_color(palette.accent)
                    .border_t_1()
                    .border_color(palette.accent_line)
                    .child(tr(
                        lang,
                        "New connection · independent terminal",
                        "新连接 · 独立终端",
                    )),
            );
            if let Some(panel) = self.panels.get(&id) {
                page = page.child(
                    div()
                        .h(px(if narrow { 110. } else { 180. }))
                        .min_h_0()
                        .overflow_hidden()
                        .child(panel.clone()),
                );
            }
        }
        page.child(footer).test_support().into_any_element()
    }
    fn render_narrow_command_directory(
        &self,
        reading: &HistoryReading,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = UiSemanticPalette::current(cx);
        let lang = self.lang();
        v_flex()
            .id("history-narrow-directory")
            .absolute()
            .right_0()
            .top_0()
            .bottom_0()
            .w(px(260.))
            .min_h_0()
            .bg(palette.card)
            .border_l_1()
            .border_color(palette.border_subtle)
            .child(
                Button::new("history-narrow-directory-close")
                    .ghost()
                    .small()
                    .label(tr(lang, "Close command directory", "收起命令目录"))
                    .on_click(cx.listener(|shell, _, _, cx| {
                        shell.recent_page.command_directory_open = false;
                        cx.notify();
                    })),
            )
            .child(
                v_flex()
                    .id("history-narrow-directory-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(reading.commands.iter().map(|event| {
                        let event = event.clone();
                        Button::new(SharedString::from(format!(
                            "history-narrow-directory-command-{}",
                            event.id.prompt_generation
                        )))
                        .ghost()
                        .xsmall()
                        .label(event.command.expose().to_owned())
                        .on_click(cx.listener(
                            move |shell, _, window, cx| {
                                shell.locate_history_command(&event, window, cx)
                            },
                        ))
                    })),
            )
            .into_any_element()
    }
    fn locate_history_command(
        &mut self,
        event: &CommandEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let segment = event.recording.and_then(|anchor| {
            self.recent_page
                .reading
                .as_ref()?
                .index
                .as_ref()?
                .segments
                .iter()
                .find(|segment| segment.id == anchor.segment_id && !segment.missing)
                .cloned()
                .map(|segment| (segment, anchor.offset_ms as f64 / 1000.))
        });
        if let Some((segment, position)) = segment {
            self.load_history_segment(segment, Some(position), window, cx);
        } else {
            let message = tr(
                self.lang(),
                "No recording covers this command (recording was stopped or removed).",
                "这条命令无对应录像（当时未录制或录像已删除）。",
            );
            if let Some(reading) = self.recent_page.reading.as_mut() {
                reading.error = Some(message.into());
            }
            cx.notify();
        }
    }
    pub(super) fn reconnect_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reconnect_history_with(window, cx, |shell, host, window, cx| {
            shell.launch_saved_host(host, window, cx)
        });
    }
    fn reconnect_history_with(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        connect: impl FnOnce(&mut Self, &pipit_core::HostProfile, &mut Window, &mut Context<Self>),
    ) {
        if !self.workspace_ui_unlocked() {
            return;
        }
        let Some(reading) = self.recent_page.reading.as_ref() else {
            return;
        };
        if reading.reconnected.is_some_and(|id| {
            self.registry
                .get(id)
                .is_some_and(|handle| handle.metadata().state.is_active())
        }) {
            return;
        }
        let Some(host) = reading
            .row
            .host_id
            .and_then(|id| self.vault.get_host(id).ok())
        else {
            return;
        };
        if reading
            .expected_destination
            .as_ref()
            .is_none_or(|expected| {
                *expected
                    != destination_fingerprint(
                        host.protocol.protocol_label(),
                        &host.connection_address(),
                    )
            })
        {
            return;
        }
        let history_prefill = build_reconnect_history_prefill(reading, self.lang(), cx);
        let before: HashSet<_> = self
            .registry
            .list()
            .iter()
            .map(|metadata| metadata.id)
            .collect();
        connect(self, &host, window, cx);
        let fresh = self
            .registry
            .list()
            .iter()
            .find(|metadata| !before.contains(&metadata.id))
            .map(|metadata| metadata.id);
        if let Some(fresh_id) = fresh {
            if !history_prefill.is_empty()
                && let Some(terminal) = self
                    .registry
                    .get(fresh_id)
                    .and_then(|handle| handle.runtime_as::<TerminalSession>())
            {
                terminal.engine().feed_bytes(&history_prefill);
            }
            self.recent_page.request_generation += 1;
            self.recent_page.seek_task = None;
            self.recent_page.reading = None;
            self.select_session_tab(fresh_id, window, cx);
        }
        cx.notify();
    }
    #[allow(dead_code)]
    fn delete_reading_recording(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self
            .recent_page
            .reading
            .as_ref()
            .and_then(|reading| reading.index.clone())
        else {
            return;
        };
        let mut flush = None;
        if let Some(terminal) = self
            .registry
            .get(index.session)
            .and_then(|handle| handle.runtime_as::<TerminalSession>())
        {
            if terminal
                .recording_index()
                .is_some_and(|current| current.attempt == index.attempt)
            {
                terminal.stop_recording();
                match terminal.recording_flush() {
                    Ok(reply) => flush = Some(reply),
                    Err(error) => {
                        self.toast_message = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                }
            }
        }
        self.recent_page.request_generation += 1;
        self.recent_page.seek_task = None;
        if let Some(reading) = self.recent_page.reading.as_mut() {
            reading.player = None;
            reading.view = None;
            reading.playing = false;
        }
        let store = self.local_history.clone();
        let recordings_directory = self.recordings_directory.clone();
        let id = index.attempt.id;
        let attempt = index.attempt;
        let session = index.session;
        let segments = index.segments.iter().map(|segment| segment.id).collect();
        cx.spawn(async move |shell, cx| {
            let ready = if let Some(flush) = flush {
                super::history_services::wait_worker(flush, cx.background_executor().clone()).await
            } else {
                Ok(())
            };
            let result = if let Err(error) = ready {
                Err(std::io::Error::other(error))
            } else {
                cx.background_executor()
                    .spawn(async move {
                        pipit_terminal::delete_recording_index(&recordings_directory, &index)
                    })
                    .await
            };
            let _ = shell.update(cx, |shell, cx| {
                shell.recent_page.request_generation += 1;
                shell.recent_page.seek_task = None;
                match result {
                    Ok(()) => {
                        if let Err(error) = store.remove_recording_anchors(segments) {
                            shell.toast_message = Some(error.to_string());
                        }
                        shell
                            .recent_page
                            .recordings
                            .retain(|index| index.attempt.id != id);
                        if let Some(terminal) = shell
                            .registry
                            .get(session)
                            .and_then(|handle| handle.runtime_as::<TerminalSession>())
                        {
                            terminal.forget_recording(attempt);
                        }
                        if let Some(reading) = shell
                            .recent_page
                            .reading
                            .as_mut()
                            .filter(|reading| reading.row.attempt.id == id)
                        {
                            reading.index = None;
                            reading.selected_segment = None;
                            for event in &mut reading.commands {
                                event.recording = None;
                            }
                        }
                    }
                    Err(error) => shell.toast_message = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn format_timeline_day_label(date: &str, lang: pipit_core::ResolvedLanguage) -> String {
    let now_ms = pipit_core::now_ms().max(0) as u64;
    let today = local_date(now_ms);
    if date == today {
        return tr(lang, "Today", "今天").to_owned();
    }
    let yesterday = local_date(now_ms.saturating_sub(86_400_000));
    if date == yesterday {
        return tr(lang, "Yesterday", "昨天").to_owned();
    }
    date.to_owned()
}

fn format_duration_label(elapsed_ms: Option<u64>, lang: pipit_core::ResolvedLanguage) -> String {
    let Some(ms) = elapsed_ms else {
        return "—".to_owned();
    };
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    if mins > 0 {
        if lang.is_zh() {
            format!("{mins} 分 {secs} 秒")
        } else {
            format!("{mins}m {secs}s")
        }
    } else if lang.is_zh() {
        format!("{secs} 秒")
    } else {
        format!("{secs}s")
    }
}

fn format_mm_ss(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    format!("{:02}:{:02}", total / 60, total % 60)
}

/// Build local-only display bytes summarizing the previous session's terminal output
/// (when a recording is loaded) or saved commands, followed by a divider line.
/// Fed strictly into the local `TerminalEngine` and never sent over SSH.
fn build_reconnect_history_prefill(
    reading: &HistoryReading,
    lang: pipit_core::ResolvedLanguage,
    cx: &App,
) -> Vec<u8> {
    let mut lines: Vec<String> = Vec::new();
    if let Some(engine) = reading
        .view
        .as_ref()
        .and_then(|view| view.read(cx).engine())
    {
        let snapshot = engine.snapshot(true);
        let extracted: Vec<String> = snapshot
            .cells
            .iter()
            .map(|row| {
                row.iter()
                    .filter(|cell| !cell.flags.wide_char_spacer)
                    .map(|cell| cell.c)
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        let first_non_empty = extracted.iter().position(|line| !line.is_empty());
        let last_non_empty = extracted.iter().rposition(|line| !line.is_empty());
        if let (Some(start), Some(end)) = (first_non_empty, last_non_empty) {
            let slice = &extracted[start..=end];
            let skip = slice.len().saturating_sub(80);
            lines.extend(slice[skip..].iter().cloned());
        }
    }
    if lines.is_empty() && !reading.commands.is_empty() {
        let skip = reading.commands.len().saturating_sub(50);
        for event in &reading.commands[skip..] {
            lines.push(format!(
                "[{}] ❯ {}",
                local_time(event.submitted_ms),
                event.command.expose()
            ));
        }
    }
    if lines.is_empty() {
        return Vec::new();
    }
    let mut out = String::new();
    out.push_str("\x1b[2m");
    for line in &lines {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str("\x1b[0m\x1b[90m──────── ");
    out.push_str(tr(
        lang,
        "Previous session ended · New connection below",
        "历史会话已结束 · 以下为新连接",
    ));
    out.push_str(" ────────\x1b[0m\r\n\r\n");
    out.into_bytes()
}
