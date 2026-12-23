use std::time::{Duration, Instant};

use gpui_kit::{Context, Window};
use pipit_core::{SessionId, SessionState};
use pipit_transport::{SftpEntry, TransferState};
use uuid::Uuid;

use crate::i18n::tr;

use super::{AppShell, ShellAsyncMessage};

const REFRESH_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum SftpRefreshSurface {
    Drawer,
    Workspace,
}

pub(super) struct SftpAutoRefresh {
    hovered: bool,
    next_refresh: Instant,
    request_id: Uuid,
    pending: bool,
    result: Option<Result<Vec<SftpEntry>, String>>,
    error: Option<String>,
    silent_pending: bool,
    silent_dirty: bool,
    silent_request_id: Uuid,
}

enum RefreshAction {
    Wait,
    Start(Uuid),
    Apply(Result<Vec<SftpEntry>, String>),
}

impl SftpAutoRefresh {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            hovered: false,
            next_refresh: now + REFRESH_INTERVAL,
            request_id: Uuid::nil(),
            pending: false,
            result: None,
            error: None,
            silent_pending: false,
            silent_dirty: false,
            silent_request_id: Uuid::nil(),
        }
    }

    pub(super) fn reset(&mut self, now: Instant) {
        self.request_id = Uuid::new_v4();
        self.pending = false;
        self.result = None;
        self.error = None;
        self.silent_pending = false;
        self.silent_dirty = false;
        self.silent_request_id = Uuid::new_v4();
        self.next_refresh = now + REFRESH_INTERVAL;
    }

    fn begin_silent_refresh(&mut self) -> Option<Uuid> {
        if self.silent_pending {
            self.silent_dirty = true;
            return None;
        }
        self.silent_pending = true;
        self.silent_dirty = false;
        self.silent_request_id = Uuid::new_v4();
        Some(self.silent_request_id)
    }

    /// Returns `(accepted, should_rerun)`.
    fn finish_silent_refresh(&mut self, request_id: Uuid, now: Instant) -> (bool, bool) {
        if !self.silent_pending || self.silent_request_id != request_id {
            return (false, false);
        }
        self.silent_pending = false;
        self.next_refresh = now + REFRESH_INTERVAL;
        let rerun = std::mem::take(&mut self.silent_dirty);
        (true, rerun)
    }

    fn clear_error(&mut self) {
        self.error = None;
    }

    fn set_hovered(&mut self, hovered: bool, now: Instant) {
        if self.hovered != hovered {
            self.hovered = hovered;
            self.next_refresh = now + REFRESH_INTERVAL;
        }
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn receive(&mut self, request_id: Uuid, result: Result<Vec<SftpEntry>, String>) {
        if self.pending && self.request_id == request_id {
            self.result = Some(result);
        }
    }

    fn poll(&mut self, now: Instant, paused: bool) -> RefreshAction {
        if paused || self.hovered {
            self.next_refresh = now + REFRESH_INTERVAL;
            return RefreshAction::Wait;
        }
        if now < self.next_refresh {
            return RefreshAction::Wait;
        }
        if let Some(result) = self.result.take() {
            self.pending = false;
            self.error = result.as_ref().err().cloned();
            self.next_refresh = now + REFRESH_INTERVAL;
            return RefreshAction::Apply(result);
        }
        if self.pending {
            return RefreshAction::Wait;
        }
        self.request_id = Uuid::new_v4();
        self.pending = true;
        RefreshAction::Start(self.request_id)
    }
}

impl AppShell {
    pub(super) fn set_sftp_auto_refresh_hover(
        &mut self,
        surface: SftpRefreshSurface,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        if hovered {
            self.sftp_auto_refresh_hovered.insert(surface);
        } else {
            self.sftp_auto_refresh_hovered.remove(&surface);
        }
        if surface == self.visible_sftp_auto_refresh_surface()
            && let Some(id) = self.visible_sftp_auto_refresh_session()
            && let Some(state) = self.session_drawers.get_mut(&id)
        {
            state
                .browser
                .auto_refresh
                .set_hovered(hovered, cx.background_executor().now());
        }
    }

    fn visible_sftp_auto_refresh_surface(&self) -> SftpRefreshSurface {
        if self.file_workspace_visible() {
            SftpRefreshSurface::Workspace
        } else {
            SftpRefreshSurface::Drawer
        }
    }

    fn visible_sftp_auto_refresh_session(&self) -> Option<SessionId> {
        if self.file_workspace_visible() {
            return self.files.session();
        }
        let active = self.contextual_session()?;
        (self.is_left_sftp_visible(active)
            && !self.session_is_locked(active)
            && !self.notes.library
            && !self.snippets.library)
            .then(|| self.sftp_drawer_session(active))
    }

    fn sftp_auto_refresh_allowed(
        &self,
        id: SessionId,
        window: &Window,
        cx: &Context<Self>,
    ) -> bool {
        window.is_visible()
            && window.is_window_active()
            && !cx.has_active_drag()
            && self.sftp_resizing.is_none()
            && self.active_modal.is_none()
            && self.active_context_menu.is_none()
            && (!self.file_workspace_visible() || !self.files.is_interacting(window, cx))
            && self
                .registry
                .get(id)
                .is_some_and(|session| matches!(session.metadata().state, SessionState::Running))
            && self.session_drawers.get(&id).is_some_and(|state| {
                state.sftp.is_some()
                    && state.sftp_navigation.pending.is_none()
                    && state.sftp_error.is_none()
                    && !state
                        .browser
                        .is_interacting(&state.sftp_navigation.cwd, window, cx)
            })
            && !self.transfer_manager.list().iter().any(|job| {
                job.target.session == id
                    && (job.state.is_active() || matches!(job.state, TransferState::Conflict))
            })
    }

    pub(super) fn tick_sftp_auto_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let visible = self.visible_sftp_auto_refresh_session();
        if let Some(id) = visible
            && window.is_visible()
            && !cx.has_active_drag()
        {
            self.poll_sftp_follow_terminal_cwd(id, window, cx);
        }
        if window.is_visible()
            && matches!(
                self.active_right_tool,
                Some(
                    super::drawers::RightRailTool::Monitor
                        | super::drawers::RightRailTool::Processes
                        | super::drawers::RightRailTool::Containers
                )
            )
        {
            cx.notify();
        }
        let surface = self.visible_sftp_auto_refresh_surface();
        self.sftp_auto_refresh_hovered
            .retain(|hovered| visible.is_some() && *hovered == surface);
        let hovered = self.sftp_auto_refresh_hovered.contains(&surface);
        let sessions: Vec<_> = self.session_drawers.keys().copied().collect();
        for id in sessions {
            let paused = visible != Some(id) || !self.sftp_auto_refresh_allowed(id, window, cx);
            let state = self.session_drawers.get_mut(&id).unwrap();
            state
                .browser
                .auto_refresh
                .set_hovered(visible == Some(id) && hovered, now);
            match state.browser.auto_refresh.poll(now, paused) {
                RefreshAction::Wait => {}
                RefreshAction::Apply(result) => {
                    if let Ok(entries) = result {
                        state.browser.reconcile_selection(&entries);
                        state.sftp_entries = entries;
                    }
                    cx.notify();
                }
                RefreshAction::Start(request_id) => {
                    let Some(sftp) = state.sftp.clone() else {
                        state.browser.auto_refresh.reset(now);
                        continue;
                    };
                    let directory = state.sftp_navigation.cwd.clone();
                    let tx = self.async_tx.clone();
                    let lang = self.lang();
                    self.tokio_handle.spawn(async move {
                        let result = match tokio::time::timeout(
                            Duration::from_secs(20),
                            sftp.list_dir(&directory),
                        )
                        .await
                        {
                            Ok(result) => result.map_err(|error| error.to_string()),
                            Err(_) => Err(tr(
                                lang,
                                "Remote directory request timed out",
                                "远程目录请求超时",
                            )
                            .to_owned()),
                        };
                        let _ = tx
                            .send(ShellAsyncMessage::SftpAutoRefreshLoaded {
                                session_id: id,
                                request_id,
                                result,
                            })
                            .await;
                    });
                }
            }
        }
    }

    pub(super) fn complete_sftp_auto_refresh(
        &mut self,
        id: SessionId,
        request_id: Uuid,
        result: Result<Vec<SftpEntry>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.session_drawers.get_mut(&id) {
            state.browser.auto_refresh.receive(request_id, result);
            self.tick_sftp_auto_refresh(window, cx);
        }
    }

    /// Triggers a seamless background `list_dir` without setting `sftp_navigation.pending`,
    /// clearing selection, or flashing a loading placeholder. Concurrent calls coalesce
    /// into at most one in-flight RPC plus one follow-up refresh.
    pub(super) fn start_silent_sftp_refresh(&mut self, id: SessionId, _cx: &mut Context<Self>) {
        let Some(state) = self.session_drawers.get_mut(&id) else {
            return;
        };
        if state.sftp_navigation.pending.is_some() {
            return;
        }
        let Some(sftp) = state.sftp.clone() else {
            return;
        };
        let Some(request_id) = state.browser.auto_refresh.begin_silent_refresh() else {
            return;
        };
        let directory = state.sftp_navigation.cwd.clone();
        let tx = self.async_tx.clone();
        self.tokio_handle.spawn(async move {
            let result = tokio::time::timeout(Duration::from_secs(20), sftp.list_dir(&directory))
                .await
                .ok()
                .and_then(Result::ok);
            let _ = tx
                .send(ShellAsyncMessage::SftpSilentRefreshLoaded {
                    session_id: id,
                    request_id,
                    directory,
                    result,
                })
                .await;
        });
    }

    pub(super) fn complete_silent_sftp_refresh(
        &mut self,
        id: SessionId,
        request_id: Uuid,
        directory: String,
        result: Option<Vec<SftpEntry>>,
        cx: &mut Context<Self>,
    ) {
        let now = cx.background_executor().now();
        let mut rerun = false;
        if let Some(state) = self.session_drawers.get_mut(&id) {
            if state.sftp_navigation.cwd != directory || state.sftp_navigation.pending.is_some() {
                let _ = state
                    .browser
                    .auto_refresh
                    .finish_silent_refresh(request_id, now);
                return;
            }
            let (accepted, should_rerun) = state
                .browser
                .auto_refresh
                .finish_silent_refresh(request_id, now);
            if !accepted {
                return;
            }
            rerun = should_rerun;
            if let Some(entries) = result {
                state.browser.auto_refresh.clear_error();
                if !sftp_entries_equal(&state.sftp_entries, &entries) {
                    state.browser.reconcile_selection(&entries);
                    state.sftp_entries = entries;
                    cx.notify();
                }
            }
        }
        if rerun {
            self.start_silent_sftp_refresh(id, cx);
        }
    }
}

fn sftp_entries_equal(a: &[SftpEntry], b: &[SftpEntry]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(lhs, rhs)| {
            lhs.name == rhs.name
                && lhs.path == rhs.path
                && lhs.is_dir == rhs.is_dir
                && lhs.size == rhs.size
                && lhs.permissions == rhs.permissions
                && lhs.mtime == rhs.mtime
        })
}

#[cfg(test)]
mod tests {
    use super::{REFRESH_INTERVAL, RefreshAction, SftpAutoRefresh, SftpRefreshSurface};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui_kit::TestSupportExt;
    use gpui_kit::component::h_flex;
    use gpui_kit::prelude::*;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Context, Entity, Render, TestAppContext, Window, WindowOptions, div,
    };
    use parking_lot::RwLock;
    use pipit_core::{SessionId, SessionRegistry, SettingsStore};
    use pipit_vault::VaultService;

    use crate::shell::drawers::SessionDrawerState;
    use crate::shell::sftp_browser::SftpBrowser;
    use crate::shell::{ActiveWorkspaceView, AppShell};
    use crate::themes::ThemeRegistry;

    #[test]
    fn refresh_waits_ten_seconds_and_never_overlaps_requests() {
        let now = Instant::now();
        let mut refresh = SftpAutoRefresh::new(now);
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(9), false),
            RefreshAction::Wait
        ));
        let RefreshAction::Start(request) = refresh.poll(now + REFRESH_INTERVAL, false) else {
            panic!("expected the first refresh after ten seconds");
        };
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(30), false),
            RefreshAction::Wait
        ));
        refresh.receive(request, Ok(Vec::new()));
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(30), false),
            RefreshAction::Apply(Ok(_))
        ));
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(39), false),
            RefreshAction::Wait
        ));
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(40), false),
            RefreshAction::Start(_)
        ));
    }

    #[test]
    fn pointer_and_keyboard_interaction_defer_even_completed_refreshes() {
        let now = Instant::now();
        let mut refresh = SftpAutoRefresh::new(now);
        let RefreshAction::Start(request) = refresh.poll(now + REFRESH_INTERVAL, false) else {
            panic!("expected a refresh request");
        };
        refresh.set_hovered(true, now + Duration::from_secs(11));
        refresh.receive(request, Ok(Vec::new()));
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(50), false),
            RefreshAction::Wait
        ));
        refresh.set_hovered(false, now + Duration::from_secs(51));
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(60), false),
            RefreshAction::Wait
        ));
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(61), true),
            RefreshAction::Wait
        ));
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(70), false),
            RefreshAction::Wait
        ));
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(71), false),
            RefreshAction::Apply(Ok(_))
        ));
    }

    #[test]
    fn navigation_discards_old_results_and_failed_refreshes_can_retry() {
        let now = Instant::now();
        let mut refresh = SftpAutoRefresh::new(now);
        let RefreshAction::Start(old_request) = refresh.poll(now + REFRESH_INTERVAL, false) else {
            panic!("expected a refresh request");
        };
        refresh.reset(now + Duration::from_secs(11));
        refresh.receive(old_request, Ok(Vec::new()));
        let RefreshAction::Start(request) = refresh.poll(now + Duration::from_secs(21), false)
        else {
            panic!("expected a new request instead of applying the old directory");
        };
        refresh.receive(old_request, Ok(Vec::new()));
        refresh.receive(request, Err("connection lost".into()));
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(22), false),
            RefreshAction::Apply(Err(_))
        ));
        assert_eq!(refresh.error(), Some("connection lost"));
        assert!(matches!(
            refresh.poll(now + Duration::from_secs(32), false),
            RefreshAction::Start(_)
        ));
    }

    #[test]
    fn silent_refresh_coalesces_concurrent_calls_and_discards_stale_results() {
        let now = Instant::now();
        let mut refresh = SftpAutoRefresh::new(now);
        let first = refresh
            .begin_silent_refresh()
            .expect("first silent refresh starts");
        assert!(refresh.begin_silent_refresh().is_none());
        assert!(refresh.begin_silent_refresh().is_none());
        // Stale request ID is ignored.
        assert_eq!(
            refresh.finish_silent_refresh(uuid::Uuid::new_v4(), now + Duration::from_secs(1)),
            (false, false)
        );
        // Active request finishes and signals one coalesced rerun.
        assert_eq!(
            refresh.finish_silent_refresh(first, now + Duration::from_secs(1)),
            (true, true)
        );
        // Reset (e.g. navigation) invalidates in-flight silent refresh.
        let second = refresh
            .begin_silent_refresh()
            .expect("second silent refresh starts");
        refresh.reset(now + Duration::from_secs(2));
        assert_eq!(
            refresh.finish_silent_refresh(second, now + Duration::from_secs(3)),
            (false, false)
        );
    }

    struct HoverFixture(Entity<AppShell>);

    impl Render for HoverFixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let panel = self.0.update(cx, |shell, cx| {
                shell.render_left_sftp_panel(cx).into_any_element()
            });
            let focus = self.0.read(cx).focus_handle.clone();
            h_flex().size_full().track_focus(&focus).child(panel).child(
                div()
                    .id("sftp-hover-outside")
                    .flex_1()
                    .h_full()
                    .test_support(),
            )
        }
    }

    #[gpui_kit::test]
    fn sftp_pointer_pause_survives_keyboard_input_and_tab_switches(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let sessions = [SessionId::new(), SessionId::new()];
        let (handle, fixture) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let shell = cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault,
                        settings,
                        Arc::new(RwLock::new(ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                });
                shell.update(cx, |shell, cx| {
                    for id in sessions {
                        let browser = SftpBrowser::new(id, shell.lang(), window, cx);
                        shell
                            .session_drawers
                            .insert(id, SessionDrawerState::new(None, false, browser));
                    }
                    shell.active_session = Some(sessions[0]);
                    shell.active_view = ActiveWorkspaceView::Session(sessions[0]);
                });
                cx.new(|cx| {
                    cx.observe(&shell, |_, _, cx| cx.notify()).detach();
                    HoverFixture(shell)
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let shell = fixture.read(cx).0.clone();
            let focus = shell.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
            window.hover("left-sftp-panel", cx);
            window.hover("left-sftp-close", cx);
            assert!(
                shell
                    .read(cx)
                    .sftp_auto_refresh_hovered
                    .contains(&SftpRefreshSurface::Drawer)
            );
            window.press("a", cx);
            window.render_frame(cx);
            assert!(
                shell
                    .read(cx)
                    .sftp_auto_refresh_hovered
                    .contains(&SftpRefreshSurface::Drawer)
            );
            shell.update(cx, |shell, cx| {
                shell.active_session = Some(sessions[1]);
                shell.active_view = ActiveWorkspaceView::Session(sessions[1]);
                cx.notify();
            });
            window.render_frame(cx);
            assert!(
                shell
                    .read(cx)
                    .sftp_auto_refresh_hovered
                    .contains(&SftpRefreshSurface::Drawer)
            );
            window.hover("sftp-hover-outside", cx);
            assert!(
                !shell
                    .read(cx)
                    .sftp_auto_refresh_hovered
                    .contains(&SftpRefreshSurface::Drawer)
            );
            window.remove_window();
        })
        .unwrap();
    }
}
