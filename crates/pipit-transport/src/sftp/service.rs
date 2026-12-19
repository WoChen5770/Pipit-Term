use super::scp::ScpService;
use super::*;

enum Backend {
    Sftp(SftpBackend),
    Scp(ScpService),
}

pub struct SftpService {
    backend: Backend,
}

impl SftpService {
    pub async fn from_ssh(connection: &SshConnectionHandle) -> CoreResult<Self> {
        let backend = match SftpBackend::from_ssh(connection).await {
            Ok(service) => Backend::Sftp(service),
            Err(sftp_error) => {
                let service =
                    tokio::time::timeout(Duration::from_secs(6), ScpService::connect(connection))
                        .await
                        .map_err(|_| {
                            CoreError::Transport(format!(
                                "{sftp_error}; SCP initialization timed out"
                            ))
                        })?
                        .map_err(|error| {
                            CoreError::Transport(format!("{sftp_error}; SCP unavailable: {error}"))
                        })?;
                Backend::Scp(service)
            }
        };
        Ok(Self { backend })
    }

    pub fn protocol_label(&self) -> &'static str {
        match self.backend {
            Backend::Sftp(_) => "SFTP",
            Backend::Scp(_) => "SCP",
        }
    }

    pub async fn list_dir(&self, path: &str) -> CoreResult<Vec<SftpEntry>> {
        match &self.backend {
            Backend::Sftp(service) => service.list_dir(path).await,
            Backend::Scp(service) => service.list_dir(path).await,
        }
    }

    pub async fn stat(&self, path: &str) -> CoreResult<FileAttributes> {
        match &self.backend {
            Backend::Sftp(service) => service.stat(path).await,
            Backend::Scp(service) => service.stat(path).await,
        }
    }

    pub async fn realpath(&self, path: &str) -> CoreResult<String> {
        match &self.backend {
            Backend::Sftp(service) => service.realpath(path).await,
            Backend::Scp(service) => service.realpath(path).await,
        }
    }

    pub async fn create_file(&self, path: &str) -> CoreResult<()> {
        match &self.backend {
            Backend::Sftp(service) => service.create_file(path).await,
            Backend::Scp(service) => service.create_file(path).await,
        }
    }

    pub async fn mkdir(&self, path: &str) -> CoreResult<()> {
        match &self.backend {
            Backend::Sftp(service) => service.mkdir(path).await,
            Backend::Scp(service) => service.mkdir(path).await,
        }
    }

    pub async fn rename(&self, old: &str, new: &str) -> CoreResult<()> {
        match &self.backend {
            Backend::Sftp(service) => service.rename(old, new).await,
            Backend::Scp(service) => service.rename(old, new).await,
        }
    }

    pub async fn remove_file(&self, path: &str) -> CoreResult<()> {
        match &self.backend {
            Backend::Sftp(service) => service.remove_file(path).await,
            Backend::Scp(service) => service.remove_file(path).await,
        }
    }

    pub async fn remove_dir(&self, path: &str) -> CoreResult<()> {
        match &self.backend {
            Backend::Sftp(service) => service.remove_dir(path).await,
            Backend::Scp(service) => service.remove_dir(path).await,
        }
    }

    pub async fn chmod(&self, path: &str, mode: u32) -> CoreResult<()> {
        match &self.backend {
            Backend::Sftp(service) => service.chmod(path, mode).await,
            Backend::Scp(service) => service.chmod(path, mode).await,
        }
    }

    pub async fn download_file(
        &self,
        remote: &str,
        local: &Path,
        progress: Arc<AtomicU64>,
        cancel: CancellationToken,
    ) -> CoreResult<()> {
        self.download(
            remote,
            local,
            &TransferCopy::new(progress, cancel, ConflictPolicy::Ask),
        )
        .await
        .map(|_| ())
        .map_err(|error| CoreError::Transport(error.to_string()))
    }

    pub async fn upload_file(
        &self,
        local: &Path,
        remote: &str,
        progress: Arc<AtomicU64>,
        cancel: CancellationToken,
    ) -> CoreResult<()> {
        self.upload(
            local,
            remote,
            &TransferCopy::new(progress, cancel, ConflictPolicy::Ask),
        )
        .await
        .map(|_| ())
        .map_err(|error| CoreError::Transport(error.to_string()))
    }

    pub async fn download(
        &self,
        remote: &str,
        local: &Path,
        options: &TransferCopy,
    ) -> Result<TransferOutcome<PathBuf>, TransferError> {
        match &self.backend {
            Backend::Sftp(service) => service.download(remote, local, options).await,
            Backend::Scp(service) => service.download(remote, local, options).await,
        }
    }

    pub async fn upload(
        &self,
        local: &Path,
        remote: &str,
        options: &TransferCopy,
    ) -> Result<TransferOutcome<String>, TransferError> {
        match &self.backend {
            Backend::Sftp(service) => service.upload(local, remote, options).await,
            Backend::Scp(service) => service.upload(local, remote, options).await,
        }
    }

    pub(crate) async fn download_directory(
        &self,
        remote: &str,
        local: &Path,
        options: &TransferCopy,
        total: &AtomicU64,
    ) -> Result<TransferOutcome<String>, TransferError> {
        match &self.backend {
            Backend::Sftp(service) => {
                service
                    .download_directory(remote, local, options, total)
                    .await
            }
            Backend::Scp(service) => {
                service
                    .download_directory(remote, local, options, total)
                    .await
            }
        }
    }

    pub(crate) async fn upload_directory(
        &self,
        local: &Path,
        remote: &str,
        options: &TransferCopy,
        total: &AtomicU64,
    ) -> Result<TransferOutcome<String>, TransferError> {
        match &self.backend {
            Backend::Sftp(service) => {
                service
                    .upload_directory(local, remote, options, total)
                    .await
            }
            Backend::Scp(service) => {
                service
                    .upload_directory(local, remote, options, total)
                    .await
            }
        }
    }

    pub async fn read_text(&self, path: &str) -> Result<RemoteText, TransferError> {
        match &self.backend {
            Backend::Sftp(service) => service.read_text(path).await,
            Backend::Scp(service) => service.read_text(path).await,
        }
    }

    pub async fn save_text(
        &self,
        path: &str,
        text: &str,
        policy: RemoteEditPolicy,
        cancel: CancellationToken,
    ) -> Result<(SftpRevision, Option<String>), TransferError> {
        match &self.backend {
            Backend::Sftp(service) => service.save_text(path, text, policy, cancel).await,
            Backend::Scp(_) => Err(TransferError::Unsupported(
                "revision-guarded editing over SCP",
            )),
        }
    }

    pub async fn deploy_public_key(&self, key: &str) -> Result<bool, TransferError> {
        match &self.backend {
            Backend::Sftp(service) => service.deploy_public_key(key).await,
            Backend::Scp(_) => Err(TransferError::Unsupported(
                "revision-guarded key deployment over SCP",
            )),
        }
    }

    #[cfg(test)]
    pub(crate) async fn deploy_public_key_at(
        &self,
        home: &str,
        key: &str,
    ) -> Result<bool, TransferError> {
        match &self.backend {
            Backend::Sftp(service) => service.deploy_public_key_at(home, key).await,
            Backend::Scp(_) => Err(TransferError::Unsupported(
                "revision-guarded key deployment over SCP",
            )),
        }
    }
}
