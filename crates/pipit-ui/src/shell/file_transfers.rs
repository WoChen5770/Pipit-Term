use std::path::PathBuf;

use gpui_kit::*;
use pipit_core::{SessionId, SessionState};
use pipit_terminal::zmodem;
use pipit_transport::{
    SftpEntry, SshConnectionHandle, TransferError, TransferOperation, TransferTarget,
};

use super::AppShell;
use crate::i18n::tr;
use pipit_transport::safe_download_name;

#[derive(Clone, Copy)]
pub(super) enum SftpUploadKind {
    Files,
    Folder,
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
                        tr(shell.lang(), "Could not select upload files", "无法选择上传文件")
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
