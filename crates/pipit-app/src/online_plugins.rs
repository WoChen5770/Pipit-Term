//! `reqwest`-backed implementation of [`OnlinePluginService`] with streaming
//! downloads, throttled percentage progress, SHA-256/size verification, and
//! atomic installation via [`PluginManager`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use pipit_core::external_plugin_service::PluginError as ServicePluginError;
use pipit_core::online_plugin_registry::{
    MAX_ONLINE_PACKAGE_BYTES, MAX_REGISTRY_BYTES, OFFICIAL_PLUGIN_REGISTRY_URL,
    OnlineInstallPhase, OnlineInstallProgress, OnlineInstallRequest, OnlinePluginCatalog,
    OnlinePluginError, OnlinePluginService, OnlineProgressCallback, OnlineServiceFuture,
    compute_download_percent, is_valid_sha256_hex, resolve_package_url_with_base,
    resolve_registry_url_with_base,
};
use reqwest::Client;
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;
use tokio_util::sync::CancellationToken;

use crate::external_plugins::{PluginManager, service_error};

/// Production online plugin registry & streaming installer backed by `reqwest` (`rustls-tls`).
pub struct ReqwestOnlinePluginService {
    client: Client,
    plugins: Arc<PluginManager>,
    official_registry_url: String,
    allow_http_loopback: bool,
}

impl ReqwestOnlinePluginService {
    /// Construct a service enforcing HTTPS-only requests against the official registry URL.
    pub fn new(plugins: Arc<PluginManager>) -> Result<Self, OnlinePluginError> {
        let client = build_http_client(true)?;
        Ok(Self {
            client,
            plugins,
            official_registry_url: OFFICIAL_PLUGIN_REGISTRY_URL.to_owned(),
            allow_http_loopback: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        plugins: Arc<PluginManager>,
        official_registry_url: impl Into<String>,
    ) -> Result<Self, OnlinePluginError> {
        let client = build_http_client(false)?;
        Ok(Self {
            client,
            plugins,
            official_registry_url: official_registry_url.into(),
            allow_http_loopback: true,
        })
    }

    async fn fetch_registry_inner(
        &self,
        mirror: Option<String>,
    ) -> Result<OnlinePluginCatalog, OnlinePluginError> {
        let url = resolve_registry_url_with_base(
            mirror.as_deref(),
            &self.official_registry_url,
            self.allow_http_loopback,
        )?;
        let mut response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|err| OnlinePluginError::Network(err.to_string()))?;

        let status = response.status();
        if !status.is_success() {
            return Err(OnlinePluginError::HttpStatus(status.as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_REGISTRY_BYTES as u64)
        {
            return Err(OnlinePluginError::InvalidRegistry(format!(
                "registry exceeds {MAX_REGISTRY_BYTES} bytes"
            )));
        }

        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| OnlinePluginError::Network(err.to_string()))?
        {
            if body.len().saturating_add(chunk.len()) > MAX_REGISTRY_BYTES {
                return Err(OnlinePluginError::InvalidRegistry(format!(
                    "registry exceeds {MAX_REGISTRY_BYTES} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }

        OnlinePluginCatalog::parse_json(&body)
    }

    async fn install_online_inner(
        &self,
        request: OnlineInstallRequest,
        on_progress: OnlineProgressCallback,
        cancel: CancellationToken,
    ) -> Result<(), OnlinePluginError> {
        if cancel.is_cancelled() {
            return Err(OnlinePluginError::Cancelled);
        }
        let target = &request.target;
        if target.size == 0 || !is_valid_sha256_hex(target.sha256.trim()) {
            return Err(OnlinePluginError::InvalidRegistry(
                "target size or sha256 is invalid".into(),
            ));
        }
        if target.size > MAX_ONLINE_PACKAGE_BYTES {
            return Err(OnlinePluginError::SizeLimit);
        }

        let url = resolve_package_url_with_base(
            request.mirror.as_deref(),
            &target.url,
            &self.official_registry_url,
            self.allow_http_loopback,
        )?;

        let mut response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(OnlinePluginError::Cancelled),
            res = self.client.get(url).send() => {
                res.map_err(|err| OnlinePluginError::Network(err.to_string()))?
            }
        };

        let status = response.status();
        if !status.is_success() {
            return Err(OnlinePluginError::HttpStatus(status.as_u16()));
        }

        let declared_size = target.size;
        let expected_total = if declared_size > 0 {
            Some(declared_size)
        } else {
            response.content_length()
        };
        if let Some(content_len) = response.content_length() {
            if content_len > MAX_ONLINE_PACKAGE_BYTES {
                return Err(OnlinePluginError::SizeLimit);
            }
            if content_len > declared_size {
                return Err(OnlinePluginError::SizeLimit);
            }
            if content_len != declared_size {
                return Err(OnlinePluginError::IntegrityMismatch);
            }
        }

        let temp = tempfile::NamedTempFile::new()
            .map_err(|_| OnlinePluginError::Install(ServicePluginError::Io))?;
        let (std_file, temp_path) = temp.into_parts();
        let mut writer = tokio::fs::File::from_std(std_file);

        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let initial_percent = compute_download_percent(0, expected_total);
        let mut last_percent = initial_percent;
        let mut last_emit = Instant::now();
        on_progress(OnlineInstallProgress {
            phase: OnlineInstallPhase::Downloading,
            downloaded_bytes: 0,
            total_bytes: expected_total,
            percent: initial_percent,
        });

        loop {
            let chunk_opt = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(OnlinePluginError::Cancelled),
                res = response.chunk() => {
                    res.map_err(|err| OnlinePluginError::Network(err.to_string()))?
                }
            };
            let Some(chunk) = chunk_opt else {
                break;
            };
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if downloaded > MAX_ONLINE_PACKAGE_BYTES || downloaded > declared_size {
                return Err(OnlinePluginError::SizeLimit);
            }
            hasher.update(&chunk);
            writer
                .write_all(&chunk)
                .await
                .map_err(|_| OnlinePluginError::Install(ServicePluginError::Io))?;

            let percent = compute_download_percent(downloaded, expected_total);
            let now = Instant::now();
            if percent != last_percent || now.duration_since(last_emit) >= Duration::from_millis(50)
            {
                last_percent = percent;
                last_emit = now;
                on_progress(OnlineInstallProgress {
                    phase: OnlineInstallPhase::Downloading,
                    downloaded_bytes: downloaded,
                    total_bytes: expected_total,
                    percent,
                });
            }
        }

        if cancel.is_cancelled() {
            return Err(OnlinePluginError::Cancelled);
        }

        writer
            .flush()
            .await
            .map_err(|_| OnlinePluginError::Install(ServicePluginError::Io))?;
        writer
            .sync_all()
            .await
            .map_err(|_| OnlinePluginError::Install(ServicePluginError::Io))?;
        drop(writer);

        if downloaded == declared_size && last_percent != Some(100) {
            on_progress(OnlineInstallProgress {
                phase: OnlineInstallPhase::Downloading,
                downloaded_bytes: downloaded,
                total_bytes: expected_total,
                percent: Some(100),
            });
        }

        on_progress(OnlineInstallProgress {
            phase: OnlineInstallPhase::Verifying,
            downloaded_bytes: downloaded,
            total_bytes: expected_total,
            percent: Some(100),
        });

        if downloaded != declared_size {
            return Err(OnlinePluginError::IntegrityMismatch);
        }
        let actual_sha = hex::encode(hasher.finalize());
        if !actual_sha.eq_ignore_ascii_case(target.sha256.trim()) {
            return Err(OnlinePluginError::IntegrityMismatch);
        }

        if cancel.is_cancelled() {
            return Err(OnlinePluginError::Cancelled);
        }

        on_progress(OnlineInstallProgress {
            phase: OnlineInstallPhase::Installing,
            downloaded_bytes: downloaded,
            total_bytes: expected_total,
            percent: Some(100),
        });

        let plugins = Arc::clone(&self.plugins);
        let requested_tool = request.tool;
        tokio::task::spawn_blocking(move || -> Result<(), OnlinePluginError> {
            // `temp_path` stays alive until this closure finishes, then auto-deletes the temp file.
            let package = plugins
                .preview_package(&temp_path)
                .map_err(|err| OnlinePluginError::Install(service_error(err)))?;
            if package.manifest.tool_id != requested_tool {
                return Err(OnlinePluginError::ToolMismatch);
            }
            plugins
                .install(package)
                .map_err(|err| OnlinePluginError::Install(service_error(err)))?;
            Ok(())
        })
        .await
        .map_err(|_| OnlinePluginError::Install(ServicePluginError::Io))?
    }
}

fn build_http_client(https_only: bool) -> Result<Client, OnlinePluginError> {
    Client::builder()
        .https_only(https_only)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|err| OnlinePluginError::Network(err.to_string()))
}

impl OnlinePluginService for ReqwestOnlinePluginService {
    fn fetch_registry(
        &self,
        mirror: Option<String>,
    ) -> OnlineServiceFuture<'_, Result<OnlinePluginCatalog, OnlinePluginError>> {
        Box::pin(self.fetch_registry_inner(mirror))
    }

    fn install_online(
        &self,
        request: OnlineInstallRequest,
        on_progress: OnlineProgressCallback,
        cancel: CancellationToken,
    ) -> OnlineServiceFuture<'_, Result<(), OnlinePluginError>> {
        Box::pin(self.install_online_inner(request, on_progress, cancel))
    }
}

#[cfg(test)]
mod tests;
