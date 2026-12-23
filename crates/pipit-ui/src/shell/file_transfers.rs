use std::path::PathBuf;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use pipit_core::{SessionId, SessionState};
use pipit_terminal::zmodem;
use pipit_transport::{
    SftpEntry, SshConnectionHandle, TransferError, TransferJob, TransferOperation, TransferState,
    TransferTarget,
};

use super::AppShell;
use crate::i18n::tr;
use pipit_transport::safe_download_name;

#[derive(Clone, Copy)]
pub(super) enum SftpUploadKind {
    Files,
    Folder,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum TransferFilter {
    #[default]
    All,
    Active,
    Attention,
    History,
}

impl TransferFilter {
    pub fn matches(self, state: &TransferState) -> bool {
        match self {
            Self::All => true,
            Self::Active => state.is_active(),
            Self::Attention => matches!(
                state,
                TransferState::Conflict
                    | TransferState::Interrupted
                    | TransferState::Paused
                    | TransferState::Failed(_)
            ),
            Self::History => !state.is_active(),
        }
    }
}

pub(super) struct TransferCenter {
    pub search: Entity<InputState>,
    pub filter: TransferFilter,
    pub visible_limit: usize,
    _search_events: Subscription,
}

impl TransferCenter {
    pub fn new(
        lang: pipit_core::ResolvedLanguage,
        window: &mut Window,
        cx: &mut Context<AppShell>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                lang,
                "Search files, paths or hosts…",
                "搜索文件、路径或主机…",
            ))
        });
        let search_events = cx.subscribe(&search, |shell, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                shell.transfer_center.visible_limit = 100;
                cx.notify();
            }
        });
        Self {
            search,
            filter: TransferFilter::All,
            visible_limit: 100,
            _search_events: search_events,
        }
    }
}

pub(super) fn transfer_matches_query(job: &TransferJob, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let paths = match &job.operation {
        TransferOperation::Upload { local, remote }
        | TransferOperation::UploadDirectory { local, remote }
        | TransferOperation::Download { local, remote, .. }
        | TransferOperation::DownloadDirectory { local, remote } => {
            format!("{} {remote}", local.display())
        }
        TransferOperation::Stream { label, .. } => label.clone(),
        TransferOperation::File(operation) => format!("{operation:?}"),
    };
    format!(
        "{} {} {} {paths}",
        job.operation.filename(),
        job.target.title,
        job.target.destination.address
    )
    .to_lowercase()
    .contains(query)
}

impl AppShell {
    pub(super) fn offer_terminal_transfer(
        &mut self,
        session: SessionId,
        offer: zmodem::Offer,
        cx: &mut Context<Self>,
    ) {
        let Some(metadata) = self.registry.get(session).map(|handle| handle.metadata()) else {
            return;
        };
        if metadata.state != SessionState::Running || self.workspace_ui_locked() {
            return;
        }
        let lang = self.lang();
        let upload = offer.direction == zmodem::Direction::Send;
        let protocol = offer.protocol.label();
        let Some(destination) = metadata.destination.clone() else {
            return;
        };
        let target = TransferTarget {
            session,
            title: metadata.display_title().to_owned(),
            destination,
        };
        let question = if upload {
            format!(
                "{} ({protocol})",
                tr(lang, "Choose files to send", "选择发送文件")
            )
        } else {
            format!(
                "{} ({protocol})",
                tr(lang, "Choose a folder for incoming files", "选择接收目录")
            )
        };
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: upload,
            directories: !upload,
            multiple: upload && offer.protocol != zmodem::StreamProtocol::Xmodem,
            prompt: Some(format!("{question} · {}", target.destination.address).into()),
        });
        let manager = self.transfer_manager.clone();
        cx.spawn(async move |shell, cx| {
            let Some(paths) = prompt
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .filter(|paths| !paths.is_empty())
            else {
                return;
            };
            let allowed = shell
                .update(cx, |shell, _| {
                    shell
                        .registry
                        .get(session)
                        .is_some_and(|live| live.metadata().state == SessionState::Running)
                        && !shell.workspace_ui_locked()
                })
                .unwrap_or(false);
            if !allowed || offer.choose.is_closed() {
                return;
            }
            let label = if upload && paths.len() == 1 {
                paths[0]
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| protocol.into())
            } else {
                format!("{protocol} {}", tr(lang, "Files", "文件"))
            };
            let selected = if upload {
                zmodem::Selection::Send(paths)
            } else {
                zmodem::Selection::Receive(paths.into_iter().next().expect("selected path"))
            };
            let id = manager.track_stream(
                target,
                label,
                upload,
                offer.bytes,
                offer.total,
                offer.cancel,
            );
            if offer.choose.send(selected).is_err() {
                manager.finish_stream(id, Err(TransferError::Cancelled));
                return;
            }
            let _ = shell.update(cx, |_, cx| cx.notify());
            let result = match offer.result.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(zmodem::Error::Cancelled)) => Err(TransferError::Cancelled),
                Ok(Err(error)) => Err(TransferError::Failed(error.to_string())),
                Err(_) => Err(TransferError::Failed(if lang.is_zh() {
                    format!("{protocol} 连接已断开")
                } else {
                    format!("{protocol} link ended")
                })),
            };
            manager.finish_stream(id, result);
            let _ = shell.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
    pub(super) fn is_serial_session(&self, id: SessionId) -> bool {
        self.registry
            .get(id)
            .is_some_and(|handle| handle.metadata().protocol_label == "Serial")
    }

    pub(super) fn start_serial_file_transfer(
        &mut self,
        id: SessionId,
        action: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self
            .registry
            .get(id)
            .and_then(|handle| handle.runtime_as::<pipit_terminal::TerminalSession>())
        else {
            return;
        };
        let (protocol, direction) = match action {
            0 => (zmodem::StreamProtocol::Xmodem, zmodem::Direction::Send),
            1 => (zmodem::StreamProtocol::Xmodem, zmodem::Direction::Receive),
            2 => (zmodem::StreamProtocol::Ymodem, zmodem::Direction::Send),
            3 => (zmodem::StreamProtocol::Ymodem, zmodem::Direction::Receive),
            _ => return,
        };
        if let Err(error) = session.start_serial_transfer(protocol, direction) {
            self.toast_message = Some(format!(
                "{}: {error}",
                tr(self.lang(), "Serial transfer failed", "串口传输失败")
            ));
        }
        cx.notify();
    }

    pub(super) fn ready_sftp_directory(&self, id: SessionId) -> Option<String> {
        let state = self.session_drawers.get(&id)?;
        (state.sftp.is_some()
            && state.sftp_navigation.pending.is_none()
            && state.sftp_error.is_none())
        .then(|| state.sftp_navigation.cwd.clone())
    }

    pub(super) fn choose_sftp_upload(
        &mut self,
        id: SessionId,
        directory: String,
        kind: SftpUploadKind,
        cx: &mut Context<Self>,
    ) {
        let Some((target, connection)) = self.transfer_connection(id) else {
            return;
        };
        let folder = matches!(kind, SftpUploadKind::Folder);
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: !folder,
            prompt: Some(
                match kind {
                    SftpUploadKind::Files => {
                        tr(self.lang(), "Select files to upload", "选择要上传的文件")
                    }
                    SftpUploadKind::Folder => tr(
                        self.lang(),
                        "Select a folder to upload",
                        "选择要上传的文件夹",
                    ),
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let result = prompt.await;
            let _ = this.update(cx, |shell, cx| match result {
                Ok(Ok(Some(paths))) => shell.enqueue_uploads(
                    target,
                    connection,
                    &directory,
                    paths.into_iter().map(|path| (path, kind)),
                    cx,
                ),
                Ok(Err(error)) => {
                    shell.toast_message = Some(format!(
                        "{}: {error}",
                        tr(
                            shell.lang(),
                            "Could not select upload files",
                            "无法选择上传文件"
                        )
                    ));
                    cx.notify();
                }
                _ => {}
            });
        })
        .detach();
    }

    pub(super) fn drop_sftp_upload(
        &mut self,
        id: SessionId,
        directory: &str,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if let Some((target, connection)) = self.transfer_connection(id) {
            self.enqueue_uploads(
                target,
                connection,
                directory,
                paths.into_iter().map(|path| {
                    let kind = if path.is_dir() {
                        SftpUploadKind::Folder
                    } else {
                        SftpUploadKind::Files
                    };
                    (path, kind)
                }),
                cx,
            );
        }
    }

    pub(super) fn enqueue_uploads(
        &mut self,
        target: TransferTarget,
        connection: SshConnectionHandle,
        directory: &str,
        paths: impl IntoIterator<Item = (PathBuf, SftpUploadKind)>,
        cx: &mut Context<Self>,
    ) {
        let mut operations = Vec::new();
        for (local, kind) in paths {
            let Some(name) = local
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.contains('\\'))
            else {
                self.toast_message = Some(
                    tr(
                        self.lang(),
                        "Choose a file or folder with a valid Unicode name.",
                        "请选择名称有效的文件或文件夹。",
                    )
                    .into(),
                );
                continue;
            };
            let remote = format!("{}/{}", directory.trim_end_matches('/'), name);
            operations.push(match kind {
                SftpUploadKind::Files => TransferOperation::Upload { local, remote },
                SftpUploadKind::Folder => TransferOperation::UploadDirectory { local, remote },
            });
        }
        if !operations.is_empty() {
            self.transfer_manager
                .enqueue(target, &connection, operations);
        }
        cx.notify();
    }

    pub(super) fn choose_sftp_download(
        &mut self,
        id: SessionId,
        entry: SftpEntry,
        cx: &mut Context<Self>,
    ) {
        let Some((target, connection)) = self.transfer_connection(id) else {
            return;
        };
        let Some(name) = safe_download_name(&entry.name) else {
            self.toast_message = Some(
                tr(
                    self.lang(),
                    "The remote filename is invalid on this computer.",
                    "远端文件名在本机无效。",
                )
                .into(),
            );
            cx.notify();
            return;
        };
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr(self.lang(), "Choose a download folder", "选择下载目录").into()),
        });
        let name = name.to_owned();
        cx.spawn(async move |this, cx| {
            let result = prompt.await;
            let _ = this.update(cx, |shell, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(folder) = paths.into_iter().next() {
                        let operation = download_operation(entry, folder.join(name));
                        shell
                            .transfer_manager
                            .enqueue(target, &connection, [operation]);
                        cx.notify();
                    }
                }
                Ok(Err(error)) => {
                    shell.toast_message = Some(format!(
                        "{}: {error}",
                        tr(
                            shell.lang(),
                            "Could not select download folder",
                            "无法选择下载目录"
                        )
                    ));
                    cx.notify();
                }
                _ => {}
            });
        })
        .detach();
    }

    pub(super) fn transfer_connection(
        &self,
        id: SessionId,
    ) -> Option<(TransferTarget, SshConnectionHandle)> {
        let meta = self.registry.get(id)?.metadata();
        if meta.state != SessionState::Running {
            return None;
        }
        let connection = self.session_drawers.get(&id)?.ssh_conn.clone()?;
        Some((
            TransferTarget {
                session: id,
                title: meta.display_title().to_owned(),
                destination: meta.destination?,
            },
            connection,
        ))
    }

    pub(super) fn transfer_connection_for_target(
        &self,
        target: &TransferTarget,
    ) -> Option<(TransferTarget, SshConnectionHandle)> {
        self.registry.list().into_iter().find_map(|metadata| {
            metadata
                .destination
                .as_ref()
                .is_some_and(|destination| target.matches(metadata.id, destination))
                .then(|| self.transfer_connection(metadata.id))
                .flatten()
        })
    }
}

pub(super) fn download_operation(entry: SftpEntry, local: PathBuf) -> TransferOperation {
    if entry.is_dir {
        TransferOperation::DownloadDirectory {
            local,
            remote: entry.path,
        }
    } else {
        TransferOperation::Download {
            local,
            remote: entry.path,
            size: entry.size,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AppShell;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Focusable, ScrollDelta, SharedString, TestAppContext, WindowOptions, point, px,
    };
    use parking_lot::RwLock;
    use pipit_core::{AppLanguage, SessionDestination, SessionId, SessionRegistry, SettingsStore};
    use pipit_transport::{TransferOperation, TransferState, TransferTarget};
    use pipit_vault::VaultService;
    use std::sync::Arc;
    use uuid::Uuid;

    #[gpui_kit::test]
    fn transfer_history_can_load_older_records_and_search_paths(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("transfer history fixture").unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.language = AppLanguage::En;
                settings.reduce_motion = true;
            })
            .unwrap();
        let target = TransferTarget {
            session: SessionId::new(),
            title: "Fixture".into(),
            destination: SessionDestination {
                host_profile_id: Some(Uuid::new_v4()),
                address: "fixture.invalid".into(),
                temporary_ssh: false,
            },
        };
        let oldest = Uuid::new_v4();
        let jobs: Vec<_> = (0..101)
            .map(|index| {
                serde_json::json!({
                    "id": if index == 0 { oldest } else { Uuid::new_v4() },
                    "batch": Uuid::new_v4(),
                    "target": target,
                    "operation": TransferOperation::Download {
                        remote: format!("/archive/report-{index}.txt"),
                        local: directory.path().join(format!("report-{index}.txt")),
                        size: 3,
                    },
                    "state": TransferState::Completed { destination: String::new(), warning: None },
                    "bytes_done": 3, "bytes_total": 3, "generation": 1,
                })
            })
            .collect();
        std::fs::write(
            directory.path().join("transfers.json"),
            serde_json::to_vec(&serde_json::json!({ "version": 1, "jobs": jobs })).unwrap(),
        )
        .unwrap();
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        Arc::new(SessionRegistry::new()),
                        vault,
                        settings,
                        Arc::new(RwLock::new(crate::ThemeRegistry::new())),
                        runtime.handle().clone(),
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("right-rail-btn-transfers", cx);
            window.render_frame(cx);
            assert!(window.try_find("transfer-load-older").is_some());
            let oldest_copy: SharedString = format!("transfer-copy-path-{oldest}").into();
            assert!(window.try_find(oldest_copy.clone()).is_none());
            window.scroll(
                "transfer-center-scroll",
                ScrollDelta::Pixels(point(px(0.0), px(-100_000.0))),
                cx,
            );
            window.click("transfer-load-older", cx);
            window.render_frame(cx);
            assert!(window.try_find(oldest_copy.clone()).is_some());
            assert!(window.try_find("transfer-load-older").is_none());
            window.focus(&shell.read(cx).transfer_center.search.focus_handle(cx), cx);
            window.input("/archive/report-0.txt", cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let oldest_copy: SharedString = format!("transfer-copy-path-{oldest}").into();
            assert!(window.try_find(oldest_copy).is_some());
            assert!(window.try_find("transfer-load-older").is_none());
            assert_eq!(shell.read(cx).transfer_center.visible_limit, 100);
            shell.update(cx, |shell, cx| shell.open_remote_files(window, cx));
            window.render_frame(cx);
            window.click("right-rail-btn-transfers", cx);
            window.render_frame(cx);
            assert!(window.try_find("transfer-center-scroll").is_some());
            window.remove_window();
        })
        .unwrap();
    }
}
