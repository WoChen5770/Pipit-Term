use std::path::PathBuf;

use gpui_kit::*;
use pipit_core::{SessionId, SessionState};
use pipit_terminal::zmodem;
use pipit_transport::{
    SftpEntry, SshConnectionHandle, TransferError, TransferOperation, TransferState, TransferTarget,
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
    pub filter: TransferFilter,
    pub visible_limit: usize,
}

impl Default for TransferCenter {
    fn default() -> Self {
        Self {
            filter: TransferFilter::All,
            visible_limit: 100,
        }
    }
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
            let _ = shell.update(cx, |shell, cx| {
                shell.open_right_tool(super::drawers::RightRailTool::Transfers, cx);
                cx.notify();
            });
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
            if self.file_workspace_visible() {
                self.files.transfers_expanded = true;
            } else {
                self.open_right_tool(super::drawers::RightRailTool::Transfers, cx);
            }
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
                        if shell.file_workspace_visible() {
                            shell.files.transfers_expanded = true;
                        } else {
                            shell.open_right_tool(super::drawers::RightRailTool::Transfers, cx);
                        }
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
        AppContext, ScrollDelta, SharedString, TestAppContext, WindowOptions, point, px,
    };
    use parking_lot::RwLock;
    use pipit_core::{AppLanguage, SessionDestination, SessionId, SessionRegistry, SettingsStore};
    use pipit_transport::{TransferOperation, TransferState, TransferTarget};
    use pipit_vault::VaultService;
    use std::sync::Arc;
    use uuid::Uuid;

    struct IdleTestTerminal;
    impl pipit_core::TerminalTransport for IdleTestTerminal {
        fn protocol_label(&self) -> &'static str {
            "SSH"
        }
        fn write(&self, _: &[u8]) -> pipit_core::CoreResult<()> {
            Ok(())
        }
        fn resize(&self, _: pipit_core::TerminalSize) -> pipit_core::CoreResult<()> {
            Ok(())
        }
        fn take_output_rx(
            &self,
        ) -> Option<tokio::sync::mpsc::Receiver<pipit_core::TransportOutput>> {
            None
        }
        fn close(&self) -> pipit_core::CoreResult<()> {
            Ok(())
        }
    }

    #[gpui_kit::test]
    fn transfer_history_can_load_older_records_and_change_filters(cx: &mut TestAppContext) {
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
        let registry = Arc::new(SessionRegistry::new());
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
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
            // Transfers tool is hidden on HostsHome when no host session is active.
            assert!(window.try_find("right-rail-btn-transfers").is_none());
            let session = shell.update(cx, |shell, cx| {
                shell.mount_terminal_transport(
                    "Fixture".into(),
                    None,
                    None,
                    Arc::new(IdleTestTerminal),
                    pipit_core::TerminalSize::default(),
                    None,
                    window,
                    cx,
                );
                shell.active_session.unwrap()
            });
            registry
                .update_metadata(session, |meta: &mut pipit_core::SessionMetadata| {
                    meta.destination = Some(target.destination.clone());
                })
                .unwrap();
            shell.update(cx, |shell, cx| {
                shell.open_right_tool(super::super::drawers::RightRailTool::Transfers, cx);
                shell.open_right_tool(super::super::drawers::RightRailTool::Transfers, cx);
            });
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
            assert!(window.try_find("transfer-search").is_none());
            window.click("transfer-filter-1", cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let oldest_copy: SharedString = format!("transfer-copy-path-{oldest}").into();
            assert!(window.try_find(oldest_copy.clone()).is_none());
            assert!(window.try_find("transfer-load-older").is_none());
            assert_eq!(shell.read(cx).transfer_center.visible_limit, 100);
            window.click("transfer-filter-3", cx);
            window.render_frame(cx);
            assert!(window.try_find(oldest_copy).is_none());
            assert!(window.try_find("transfer-load-older").is_some());
            shell.update(cx, |shell, cx| {
                shell.open_right_tool(super::super::drawers::RightRailTool::Transfers, cx);
            });
            window.render_frame(cx);
            assert!(window.try_find("transfer-center-scroll").is_some());
            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn transfer_conflict_card_shows_overwrite_and_skip_actions(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("transfer conflict fixture").unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.language = AppLanguage::ZhCn;
                settings.reduce_motion = true;
            })
            .unwrap();
        let target = TransferTarget {
            session: SessionId::new(),
            title: "root@ecm-65cc-0009:/data01/stdsv/jar".into(),
            destination: SessionDestination {
                host_profile_id: Some(Uuid::new_v4()),
                address: "root@10.0.23.1".into(),
                temporary_ssh: false,
            },
        };
        let conflict_id = Uuid::new_v4();
        let local_path = directory
            .path()
            .join("very-long-subdir")
            .join("trade-center.jar");
        let timestamp_ms = chrono::Utc::now().timestamp_millis();
        let jobs = vec![serde_json::json!({
            "id": conflict_id,
            "batch": Uuid::new_v4(),
            "target": target,
            "operation": TransferOperation::Upload {
                local: local_path.clone(),
                remote: "/data01/stdsv/jar/trade-center.jar".into(),
            },
            "state": TransferState::Conflict,
            "bytes_done": 0, "bytes_total": 12_345_678, "generation": 1,
            "created_at_ms": timestamp_ms,
            "updated_at_ms": timestamp_ms,
        })];
        std::fs::write(
            directory.path().join("transfers.json"),
            serde_json::to_vec(&serde_json::json!({ "version": 1, "jobs": jobs })).unwrap(),
        )
        .unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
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
            let session = shell.update(cx, |shell, cx| {
                shell.mount_terminal_transport(
                    "ecm-65cc-0009".into(),
                    None,
                    None,
                    Arc::new(IdleTestTerminal),
                    pipit_core::TerminalSize::default(),
                    None,
                    window,
                    cx,
                );
                shell.active_session.unwrap()
            });
            registry
                .update_metadata(session, |meta: &mut pipit_core::SessionMetadata| {
                    meta.destination = Some(target.destination.clone());
                })
                .unwrap();
            shell.update(cx, |shell, cx| {
                shell.open_right_tool(super::super::drawers::RightRailTool::Transfers, cx);
            });
            window.render_frame(cx);
            let skip_id: SharedString = format!("transfer-skip-{conflict_id}").into();
            let overwrite_id: SharedString = format!("transfer-overwrite-{conflict_id}").into();
            let retry_id: SharedString = format!("transfer-retry-{conflict_id}").into();
            let stats_id: SharedString = format!("transfer-stats-{conflict_id}").into();
            let host_id: SharedString = format!("transfer-host-{conflict_id}").into();
            let time_id: SharedString = format!("transfer-time-{conflict_id}").into();
            let route_id: SharedString = format!("transfer-route-{conflict_id}").into();
            assert!(window.find(skip_id.clone()).visible());
            assert!(window.find(overwrite_id.clone()).visible());
            assert!(window.try_find(retry_id).is_none());
            assert_eq!(window.find(stats_id).label(), Some("11.8 MB"));
            assert_eq!(window.find(host_id).label(), Some("root@10.0.23.1"));
            assert!(window.find(time_id).visible());
            let route = window.find(route_id);
            let route_label = route.label().unwrap_or_default();
            assert!(route_label.contains(&local_path.display().to_string()));
            assert!(route_label.contains("/data01/stdsv/jar/trade-center.jar"));

            // Overwrite without an active SSH session reports a toast and leaves the conflict intact.
            window.click(overwrite_id, cx);
            window.render_frame(cx);
            assert_eq!(
                shell.read(cx).transfer_manager.list()[0].state,
                TransferState::Conflict
            );
            assert_eq!(
                shell.read(cx).toast_message.as_deref(),
                Some("请打开对应的 SSH 会话后继续此传输。")
            );

            // Skip marks the conflict as skipped immediately even without an active SSH session.
            window.click(skip_id, cx);
            window.render_frame(cx);
            assert_eq!(
                shell.read(cx).transfer_manager.list()[0].state,
                TransferState::Skipped
            );
            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn transfer_center_scopes_records_to_active_host_tab(cx: &mut TestAppContext) {
        use pipit_core::{SessionMetadata, TerminalSize};

        struct IdleTerminal;
        impl pipit_core::TerminalTransport for IdleTerminal {
            fn protocol_label(&self) -> &'static str {
                "SSH"
            }
            fn write(&self, _: &[u8]) -> pipit_core::CoreResult<()> {
                Ok(())
            }
            fn resize(&self, _: TerminalSize) -> pipit_core::CoreResult<()> {
                Ok(())
            }
            fn take_output_rx(
                &self,
            ) -> Option<tokio::sync::mpsc::Receiver<pipit_core::TransportOutput>> {
                None
            }
            fn close(&self) -> pipit_core::CoreResult<()> {
                Ok(())
            }
        }

        cx.background_executor.allow_parking();
        cx.update(gpui_kit::init);
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let vault = Arc::new(VaultService::open(&directory.path().join("vault.db")).unwrap());
        vault.initialize("transfer scope fixture").unwrap();
        let settings = Arc::new(SettingsStore::open(directory.path().join("settings.json")));
        settings
            .update(|settings| {
                settings.language = AppLanguage::ZhCn;
                settings.reduce_motion = true;
                settings.auto_open_sftp_on_ssh = false;
            })
            .unwrap();
        let registry = Arc::new(SessionRegistry::new());
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    AppShell::new(
                        registry.clone(),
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

        let host_a_profile = Uuid::new_v4();
        let host_b_profile = Uuid::new_v4();
        let dest_a = SessionDestination {
            host_profile_id: Some(host_a_profile),
            address: "root@10.0.0.1:22".into(),
            temporary_ssh: false,
        };
        let dest_b = SessionDestination {
            host_profile_id: Some(host_b_profile),
            address: "root@10.0.0.2:22".into(),
            temporary_ssh: false,
        };
        let (session_a, session_b) = cx
            .update_window(handle, |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.mount_terminal_transport(
                        "host-a".into(),
                        None,
                        None,
                        Arc::new(IdleTerminal),
                        TerminalSize::default(),
                        None,
                        window,
                        cx,
                    );
                    let session_a = shell.active_session.unwrap();
                    shell.mount_terminal_transport(
                        "host-b".into(),
                        None,
                        None,
                        Arc::new(IdleTerminal),
                        TerminalSize::default(),
                        None,
                        window,
                        cx,
                    );
                    let session_b = shell.active_session.unwrap();
                    (session_a, session_b)
                })
            })
            .unwrap();
        registry
            .update_metadata(session_a, |meta: &mut SessionMetadata| {
                meta.destination = Some(dest_a.clone());
            })
            .unwrap();
        registry
            .update_metadata(session_b, |meta: &mut SessionMetadata| {
                meta.destination = Some(dest_b.clone());
            })
            .unwrap();

        let job_a = Uuid::new_v4();
        let job_b = Uuid::new_v4();
        let saved_history = directory.path().join("host-scoped-transfers.json");
        std::fs::write(
            &saved_history,
            serde_json::to_vec(&serde_json::json!({
                "version": 1,
                "jobs": [
                    {
                        "id": job_a,
                        "batch": Uuid::new_v4(),
                        "target": {
                            "session": SessionId::new(),
                            "title": "host-a",
                            "destination": dest_a,
                        },
                        "operation": TransferOperation::Upload {
                            local: directory.path().join("a.jar"),
                            remote: "/data/a.jar".into(),
                        },
                        "state": TransferState::Failed("network reset".into()),
                        "bytes_done": 1, "bytes_total": 1, "generation": 1,
                    },
                    {
                        "id": job_b,
                        "batch": Uuid::new_v4(),
                        "target": {
                            "session": session_b,
                            "title": "host-b",
                            "destination": dest_b,
                        },
                        "operation": TransferOperation::Upload {
                            local: directory.path().join("b.jar"),
                            remote: "/data/b.jar".into(),
                        },
                        "state": TransferState::Completed { destination: String::new(), warning: None },
                        "bytes_done": 1, "bytes_total": 1, "generation": 1,
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let manager = Arc::new(pipit_transport::TransferManager::open(
            saved_history,
            2,
            runtime.handle().clone(),
        ));

        cx.update_window(handle, |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.transfer_manager = manager;
                shell.select_session_tab(session_a, window, cx);
                shell.toggle_right_tool(Some(super::super::drawers::RightRailTool::Transfers), cx);
            });
            window.render_frame(cx);
            assert!(
                window
                    .find(SharedString::from(format!("transfer-copy-path-{job_a}")))
                    .visible()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!("transfer-copy-path-{job_b}")))
                    .is_none()
            );

            // Switching to host-b shows only host-b's transfer.
            shell.update(cx, |shell, cx| {
                shell.select_session_tab(session_b, window, cx);
            });
            window.render_frame(cx);
            assert!(
                window
                    .find(SharedString::from(format!("transfer-copy-path-{job_b}")))
                    .visible()
            );
            assert!(
                window
                    .try_find(SharedString::from(format!("transfer-copy-path-{job_a}")))
                    .is_none()
            );

            // Clearing completed on host-b only removes host-b's record.
            window.click("transfer-clear-completed", cx);
            window.render_frame(cx);
            let remaining = shell.read(cx).transfer_manager.list();
            assert_eq!(remaining.len(), 1);
            assert_eq!(remaining[0].id, job_a);

            shell.update(cx, |shell, cx| {
                shell.select_session_tab(session_a, window, cx);
            });
            window.render_frame(cx);
            let cancel_id: SharedString = format!("transfer-cancel-saved-{job_a}").into();
            assert!(window.find(cancel_id.clone()).visible());
            window.click(cancel_id, cx);
            window.render_frame(cx);
            assert_eq!(
                shell.read(cx).transfer_manager.list()[0].state,
                TransferState::Cancelled
            );
            window.click("transfer-clear-completed", cx);
            window.render_frame(cx);
            assert!(shell.read(cx).transfer_manager.list().is_empty());
            assert!(
                window
                    .try_find(SharedString::from(format!("transfer-copy-path-{job_a}")))
                    .is_none()
            );

            // On HostsHome (no active host tab), the Transfers rail button and drawer are hidden.
            shell.update(cx, |shell, cx| {
                shell.focus_hosts_home(window, cx);
            });
            window.render_frame(cx);
            assert!(window.try_find("right-rail-btn-transfers").is_none());
            assert!(window.try_find("transfer-center-scroll").is_none());

            shell.update(cx, |shell, _| shell.close_workspace_sessions());
            window.remove_window();
        })
        .unwrap();
    }
}
