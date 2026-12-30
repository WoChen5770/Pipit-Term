//! Authenticated update manifests and packages. See the release manifest types
//! below for the format consumed by the application.

mod cache;
mod install;
pub mod release;

use std::collections::BTreeMap;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature as EdSignature, VerifyingKey};
use minisign_verify::{PublicKey as MinisignKey, Signature as MinisignSignature};
use reqwest::{Client, Response, Url};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt;

pub use cache::UpdateOutcome;
pub use install::{acknowledge_startup, apply_update_helper, install_on_startup};

static APPLICATION_LOCK: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

pub fn hold_application_lock() -> Result<(), Error> {
    if APPLICATION_LOCK.get().is_none() {
        let file = cache::maintenance_file()?;
        file.lock_shared()?;
        let _ = APPLICATION_LOCK.set(file);
    }
    Ok(())
}

const OFFICIAL_MANIFEST: &str =
    "https://github.com/WoChen5770/Pipit-Term/releases/latest/download/update.json";
const MAX_MANIFEST: usize = 256 * 1024;
const MAX_PACKAGE: u64 = 512 * 1024 * 1024;
/// Ed25519 artifact signatures authenticate this prefix followed by the 32
/// binary bytes of the SHA-256 digest. Minisign signs the package directly.
const PACKAGE_DOMAIN: &[u8] = b"Pipit TTY update package SHA256\0";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("This build has no configured update signing key.")]
    Unconfigured,
    #[error("The update source is invalid.")]
    InvalidSource,
    #[error("The update source is unavailable.")]
    Unavailable,
    #[error("The update manifest is invalid or does not include this platform.")]
    InvalidManifest,
    #[error("The update has an invalid signature.")]
    Signature,
    #[error("The package SHA-256 or size does not match the signed release.")]
    Integrity,
    #[error("The available release has changed. Check for updates again.")]
    Changed,
    #[error("The current installation cannot be replaced from the application.")]
    UnsupportedInstallation,
    #[error("The new installation could not be prepared.")]
    Installation,
    #[error("Another update operation is in progress.")]
    Busy,
    #[error("Close other Pipit Term windows and external MCP clients before updating.")]
    ApplicationInUse,
    #[error("There is not enough free disk space for the update.")]
    DiskSpace,
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// A JSON envelope containing the base64-encoded UTF-8 release metadata.
#[derive(Debug, Serialize, Deserialize)]
pub struct SignedManifest {
    pub payload: String,
    pub signature: ReleaseSignature,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "format", content = "signature", rename_all = "snake_case")]
pub enum ReleaseSignature {
    Ed25519(String),
    Minisign(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub version: Version,
    pub notes: String,
    pub artifacts: BTreeMap<String, Artifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    /// May be relative to the manifest URL, allowing mirrors to serve the same signed content.
    pub url: String,
    pub size: u64,
    pub sha256: String,
    pub signature: ReleaseSignature,
}

#[derive(Debug, Clone)]
pub struct AvailableRelease {
    pub version: Version,
    pub notes: String,
    source: usize,
}

#[derive(Debug, Clone)]
pub struct LatestRelease {
    pub version: Version,
    pub notes: String,
}

pub struct PendingUpdate {
    pub version: Version,
    directory: PathBuf,
    _temporary: Option<tempfile::TempDir>,
}

impl PendingUpdate {
    pub fn install(&self) -> Result<(), Error> {
        install::start(&self.directory)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DownloadProgress {
    pub downloaded: u64,
    pub total: u64,
}

struct Keys {
    ed25519: Vec<VerifyingKey>,
    minisign: Option<MinisignKey>,
}

pub struct Updater {
    client: Client,
    keys: Keys,
    feeds: Vec<Url>,
    current: Version,
    target: String,
    cache: Option<PathBuf>,
}

impl Updater {
    pub fn configured() -> Result<Self, Error> {
        Self::configured_for(&std::env::current_exe()?)
    }

    fn configured_for(installed: &Path) -> Result<Self, Error> {
        let ed25519 = option_env!("PIPIT_UPDATE_ED25519_KEY")
            .or_else(|| {
                let key = include_str!("../../../packaging/update-public-key.txt").trim();
                (!key.is_empty()).then_some(key)
            })
            .map(decode_ed_key)
            .transpose()?;
        let mut ed25519: Vec<_> = ed25519.into_iter().collect();
        let next = option_env!("PIPIT_UPDATE_ED25519_NEXT_KEY")
            .unwrap_or(include_str!(
                "../../../packaging/update-public-key-next.txt"
            ))
            .trim();
        if !next.is_empty() {
            ed25519.push(decode_ed_key(next)?);
        }
        let minisign = option_env!("PIPIT_UPDATE_MINISIGN_KEY")
            .map(|value| MinisignKey::from_base64(value.trim()).map_err(|_| Error::Signature))
            .transpose()?;
        if ed25519.is_empty() && minisign.is_none() {
            return Err(Error::Unconfigured);
        }
        let official = option_env!("PIPIT_UPDATE_OFFICIAL_URL").unwrap_or(OFFICIAL_MANIFEST);
        let mut feeds = vec![parse_url(official)?];
        if let Some(mirror) = option_env!("PIPIT_UPDATE_MIRROR_URL") {
            let mirror = parse_url(mirror)?;
            if !feeds.contains(&mirror) {
                feeds.push(mirror);
            }
        }
        let current = Version::parse(build_version()).map_err(|_| Error::InvalidManifest)?;
        let mut updater = Self::new(
            Keys { ed25519, minisign },
            feeds,
            current,
            platform_target(installed),
        )?;
        updater.cache = Some(install::cache_root(installed)?);
        Ok(updater)
    }

    fn new(keys: Keys, feeds: Vec<Url>, current: Version, target: String) -> Result<Self, Error> {
        let client = Client::builder()
            .https_only(!cfg!(test))
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            client,
            keys,
            feeds,
            current,
            target,
            cache: None,
        })
    }

    pub fn mirror_available(&self) -> bool {
        self.feeds.len() > 1
    }

    pub async fn check(&self, preferred_mirror: bool) -> Result<Option<AvailableRelease>, Error> {
        let first = usize::from(preferred_mirror && self.feeds.len() > 1);
        let mut failure = Error::Unavailable;
        let mut current = false;
        for source in [first, 1 - first] {
            if source >= self.feeds.len() {
                continue;
            }
            match self.fetch_manifest(source).await {
                Ok((manifest, _))
                    if manifest.version <= self.current
                        || (self.current.pre.is_empty() && !manifest.version.pre.is_empty()) =>
                {
                    current = true;
                }
                Ok((manifest, _)) => {
                    self.artifact(&manifest)?;
                    return Ok(Some(AvailableRelease {
                        version: manifest.version,
                        notes: manifest.notes,
                        source,
                    }));
                }
                Err(error) => failure = preferred_error(failure, error),
            }
        }
        if current { Ok(None) } else { Err(failure) }
    }

    /// Fetch the release metadata of the newest published version, even when
    /// that version is already installed.
    pub async fn latest_release(&self, preferred_mirror: bool) -> Result<LatestRelease, Error> {
        let first = usize::from(preferred_mirror && self.feeds.len() > 1);
        let mut failure = Error::Unavailable;
        for source in [first, 1 - first] {
            if source >= self.feeds.len() {
                continue;
            }
            match self.fetch_manifest(source).await {
                Ok((manifest, _)) => {
                    return Ok(LatestRelease {
                        version: manifest.version,
                        notes: manifest.notes,
                    });
                }
                Err(error) => failure = preferred_error(failure, error),
            }
        }
        Err(failure)
    }

    pub async fn download(&self, release: &AvailableRelease) -> Result<PendingUpdate, Error> {
        self.download_with_progress(release, None).await
    }

    pub async fn download_with_progress(
        &self,
        release: &AvailableRelease,
        progress: Option<tokio::sync::watch::Sender<DownloadProgress>>,
    ) -> Result<PendingUpdate, Error> {
        let mut failure = Error::Unavailable;
        for source in [release.source, 1 - release.source] {
            if source >= self.feeds.len() {
                continue;
            }
            match self.download_from(release, source, progress.as_ref()).await {
                Ok(pending) => return Ok(pending),
                Err(error) => failure = preferred_error(failure, error),
            }
        }
        Err(failure)
    }

    async fn download_from(
        &self,
        release: &AvailableRelease,
        source: usize,
        progress: Option<&tokio::sync::watch::Sender<DownloadProgress>>,
    ) -> Result<PendingUpdate, Error> {
        let (manifest, signed) = self.fetch_manifest(source).await?;
        if manifest.version != release.version || manifest.version <= self.current {
            return Err(Error::Changed);
        }
        let artifact = self.artifact(&manifest)?;
        let url = self.feeds[source]
            .join(&artifact.url)
            .map_err(|_| Error::InvalidSource)?;
        validate_url(&url)?;
        let mut response = self.get(url).await?;
        if response
            .content_length()
            .is_some_and(|size| size != artifact.size)
        {
            return Err(Error::Integrity);
        }

        let directory = if let Some(root) = &self.cache {
            cache::create_root(root)?;
            install::check_space(root, artifact.size.saturating_mul(4))?;
            tempfile::Builder::new()
                .prefix("download-")
                .tempdir_in(root)?
        } else {
            tempfile::Builder::new().prefix("pipit-update-").tempdir()?
        };
        if let Some(progress) = progress {
            progress.send_replace(DownloadProgress {
                downloaded: 0,
                total: artifact.size,
            });
        }
        let mut file = tokio::fs::File::create(directory.path().join("package")).await?;
        let mut size: u64 = 0;
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
            size = size.saturating_add(chunk.len() as u64);
            if size > artifact.size {
                return Err(Error::Integrity);
            }
            file.write_all(&chunk).await?;
            if let Some(progress) = progress {
                progress.send_replace(DownloadProgress {
                    downloaded: size,
                    total: artifact.size,
                });
            }
        }
        file.sync_all().await?;
        drop(file);
        // Verification uses a bounded read buffer and runs off the async executor.
        let keys = Keys {
            ed25519: self.keys.ed25519.clone(),
            minisign: self.keys.minisign.clone(),
        };
        let artifact = artifact.clone();
        let directory = tokio::task::spawn_blocking(move || -> Result<_, Error> {
            verify_file(&keys, &artifact, &directory.path().join("package"))?;
            std::fs::write(directory.path().join("manifest.json"), signed)?;
            Ok(directory)
        })
        .await
        .map_err(|_| Error::Integrity)??;
        if let Some(root) = &self.cache {
            let path = cache::store(root, directory, &manifest.version)?;
            Ok(PendingUpdate {
                version: manifest.version,
                directory: path,
                _temporary: None,
            })
        } else {
            Ok(PendingUpdate {
                version: manifest.version,
                directory: directory.path().to_path_buf(),
                _temporary: Some(directory),
            })
        }
    }

    async fn get(&self, url: Url) -> Result<Response, Error> {
        self.client
            .get(url)
            .send()
            .await
            .and_then(Response::error_for_status)
            .map_err(|_| Error::Unavailable)
    }

    async fn fetch_manifest(&self, source: usize) -> Result<(Manifest, Vec<u8>), Error> {
        let mut response = self.get(self.feeds[source].clone()).await?;
        let mut envelope = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
            if envelope.len().saturating_add(chunk.len()) > MAX_MANIFEST {
                return Err(Error::InvalidManifest);
            }
            envelope.extend_from_slice(&chunk);
        }
        let manifest = parse_manifest(&self.keys, &envelope)?;
        if manifest.version > self.current {
            self.artifact(&manifest)?;
        }
        Ok((manifest, envelope))
    }

    fn artifact<'a>(&self, manifest: &'a Manifest) -> Result<&'a Artifact, Error> {
        let artifact = manifest
            .artifacts
            .get(&self.target)
            .ok_or(Error::InvalidManifest)?;
        if !(1..=MAX_PACKAGE).contains(&artifact.size) || parse_digest(&artifact.sha256).is_none() {
            return Err(Error::InvalidManifest);
        }
        Ok(artifact)
    }

    fn verify_pending(&self, directory: &Path) -> Result<Version, Error> {
        self.verify_saved_package(directory, true)
    }

    fn verify_saved_package(
        &self,
        directory: &Path,
        require_newer: bool,
    ) -> Result<Version, Error> {
        let mut signed = Vec::new();
        std::fs::File::open(directory.join("manifest.json"))?
            .take((MAX_MANIFEST + 1) as u64)
            .read_to_end(&mut signed)?;
        let manifest = parse_manifest(&self.keys, &signed)?;
        if require_newer && manifest.version <= self.current {
            return Err(Error::Changed);
        }
        verify_file(
            &self.keys,
            self.artifact(&manifest)?,
            &directory.join("package"),
        )?;
        Ok(manifest.version)
    }

    pub fn restore_pending(&self) -> Result<Option<PendingUpdate>, Error> {
        let Some(root) = &self.cache else {
            return Ok(None);
        };
        let Some(directory) = cache::pending_directory(root)? else {
            return Ok(None);
        };
        match self.verify_pending(&directory) {
            Ok(version) => Ok(Some(PendingUpdate {
                version,
                directory,
                _temporary: None,
            })),
            Err(Error::Changed) => {
                cache::clear_pending(root)?;
                Ok(None)
            }
            Err(error) => {
                cache::clear_pending(root)?;
                Err(error)
            }
        }
    }

    pub fn last_outcome(&self) -> Result<Option<UpdateOutcome>, Error> {
        self.cache
            .as_deref()
            .map(cache::outcome)
            .transpose()
            .map(Option::flatten)
    }

    pub fn cache_directory(&self) -> Option<&Path> {
        self.cache.as_deref()
    }
}

pub fn build_version() -> &'static str {
    option_env!("PIPIT_VERSION")
        .unwrap_or(env!("CARGO_PKG_VERSION"))
        .trim_start_matches('v')
}

fn platform_target(executable: &Path) -> String {
    let base = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    if cfg!(windows) {
        let installed = executable
            .parent()
            .is_some_and(|parent| parent.join("unins000.exe").is_file());
        format!(
            "{base}-{}",
            if installed { "installer" } else { "portable" }
        )
    } else {
        base
    }
}

fn preferred_error(previous: Error, next: Error) -> Error {
    match (&previous, &next) {
        (_, Error::Signature | Error::Integrity) => next,
        (Error::Unavailable, _) => next,
        _ => previous,
    }
}

fn parse_url(value: &str) -> Result<Url, Error> {
    let url = Url::parse(value).map_err(|_| Error::InvalidSource)?;
    validate_url(&url)?;
    Ok(url)
}

fn validate_url(url: &Url) -> Result<(), Error> {
    let loopback = cfg!(test)
        && url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"));
    if (url.scheme() != "https" && !loopback)
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::InvalidSource);
    }
    Ok(())
}

fn decode_ed_key(value: &str) -> Result<VerifyingKey, Error> {
    let bytes: [u8; 32] = STANDARD
        .decode(value.trim())
        .map_err(|_| Error::Signature)?
        .try_into()
        .map_err(|_| Error::Signature)?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| Error::Signature)
}

/// Verify a detached Ed25519 signature using an explicitly supplied trust key.
/// Callers provide their own signing context; update signing keys are never
/// implicitly reused for other artifact types. Both inputs use standard base64.
pub fn verify_detached_ed25519(
    public_key: &str,
    signature: &str,
    message: &[u8],
) -> Result<(), Error> {
    let key = decode_ed_key(public_key)?;
    let bytes = STANDARD
        .decode(signature.trim())
        .map_err(|_| Error::Signature)?;
    let signature = EdSignature::from_slice(&bytes).map_err(|_| Error::Signature)?;
    key.verify_strict(message, &signature)
        .map_err(|_| Error::Signature)
}

fn parse_manifest(keys: &Keys, envelope: &[u8]) -> Result<Manifest, Error> {
    if envelope.len() > MAX_MANIFEST {
        return Err(Error::InvalidManifest);
    }
    let signed: SignedManifest =
        serde_json::from_slice(envelope).map_err(|_| Error::InvalidManifest)?;
    let payload = STANDARD
        .decode(signed.payload)
        .map_err(|_| Error::InvalidManifest)?;
    verify_bytes(keys, &signed.signature, &payload)?;
    let manifest: Manifest =
        serde_json::from_slice(&payload).map_err(|_| Error::InvalidManifest)?;
    if manifest.notes.len() > 32 * 1024 {
        return Err(Error::InvalidManifest);
    }
    Ok(manifest)
}

fn verify_bytes(keys: &Keys, signature: &ReleaseSignature, message: &[u8]) -> Result<(), Error> {
    match signature {
        ReleaseSignature::Ed25519(raw) => {
            let bytes = STANDARD.decode(raw).map_err(|_| Error::Signature)?;
            let signature = EdSignature::from_slice(&bytes).map_err(|_| Error::Signature)?;
            if keys
                .ed25519
                .iter()
                .any(|key| key.verify_strict(message, &signature).is_ok())
            {
                Ok(())
            } else {
                Err(Error::Signature)
            }
        }
        ReleaseSignature::Minisign(raw) => {
            let key = keys.minisign.as_ref().ok_or(Error::Signature)?;
            let signature = MinisignSignature::decode(raw).map_err(|_| Error::Signature)?;
            key.verify(message, &signature, false)
                .map_err(|_| Error::Signature)
        }
    }
}

fn parse_digest(value: &str) -> Option<[u8; 32]> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(value, &mut bytes).ok()?;
    Some(bytes)
}

fn verify_file(keys: &Keys, artifact: &Artifact, path: &Path) -> Result<(), Error> {
    let mut file = std::fs::File::open(path)?;
    if file.metadata()?.len() != artifact.size || artifact.size > MAX_PACKAGE {
        return Err(Error::Integrity);
    }
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut read = 0u64;
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        read = read.saturating_add(count as u64);
        if read > artifact.size {
            return Err(Error::Integrity);
        }
        hasher.update(&buffer[..count]);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    if read != artifact.size || Some(digest) != parse_digest(&artifact.sha256) {
        return Err(Error::Integrity);
    }
    match &artifact.signature {
        ReleaseSignature::Ed25519(_) => {
            let mut proof = PACKAGE_DOMAIN.to_vec();
            proof.extend(digest);
            verify_bytes(keys, &artifact.signature, &proof)
        }
        ReleaseSignature::Minisign(raw) => {
            file.rewind()?;
            let key = keys.minisign.as_ref().ok_or(Error::Signature)?;
            let signature = MinisignSignature::decode(raw).map_err(|_| Error::Signature)?;
            let mut verifier = key
                .verify_stream(&signature)
                .map_err(|_| Error::Signature)?;
            let mut sig_read = 0u64;
            let mut limited = file.take(artifact.size.saturating_add(1));
            loop {
                let count = limited.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                sig_read = sig_read.saturating_add(count as u64);
                if sig_read > artifact.size {
                    return Err(Error::Integrity);
                }
                verifier.update(&buffer[..count]);
            }
            if sig_read != artifact.size {
                return Err(Error::Integrity);
            }
            verifier.finalize().map_err(|_| Error::Signature)
        }
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer, SigningKey};
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn restored_cache_reverifies_package_before_installation() {
        let root = tempfile::tempdir().unwrap();
        let area = tempfile::Builder::new()
            .prefix("download-")
            .tempdir_in(root.path())
            .unwrap();
        let key = SigningKey::from_bytes(&[37; 32]);
        let package = b"fixture installer";
        std::fs::write(area.path().join("package"), package).unwrap();
        std::fs::write(
            area.path().join("manifest.json"),
            signed_fixture(package, &key),
        )
        .unwrap();
        let directory = cache::store(root.path(), area, &Version::new(1, 2, 3)).unwrap();
        let mut updater = Updater::new(
            Keys {
                ed25519: vec![key.verifying_key()],
                minisign: None,
            },
            vec![parse_url("https://example.com/update.json").unwrap()],
            Version::new(1, 0, 0),
            "test-platform".into(),
        )
        .unwrap();
        updater.cache = Some(root.path().to_owned());
        assert_eq!(
            updater.restore_pending().unwrap().unwrap().version,
            Version::new(1, 2, 3)
        );
        std::fs::write(directory.join("package"), b"fixture installeR").unwrap();
        assert!(matches!(updater.restore_pending(), Err(Error::Integrity)));
        assert!(cache::pending_directory(root.path()).unwrap().is_none());
    }

    #[test]
    fn key_transition_trusts_both_explicit_keys() {
        let old = SigningKey::from_bytes(&[31; 32]);
        let next = SigningKey::from_bytes(&[32; 32]);
        let keys = Keys {
            ed25519: vec![old.verifying_key(), next.verifying_key()],
            minisign: None,
        };
        for key in [&old, &next] {
            assert!(parse_manifest(&keys, &signed_fixture(b"fixture", key)).is_ok());
        }
        let unknown = SigningKey::from_bytes(&[33; 32]);
        assert!(matches!(
            parse_manifest(&keys, &signed_fixture(b"fixture", &unknown)),
            Err(Error::Signature)
        ));
    }

    fn signed_fixture(payload: &[u8], key: &SigningKey) -> Vec<u8> {
        let digest = Sha256::digest(payload);
        let mut proof = PACKAGE_DOMAIN.to_vec();
        proof.extend(digest);
        let sign =
            |bytes: &[u8]| ReleaseSignature::Ed25519(STANDARD.encode(key.sign(bytes).to_bytes()));
        let manifest = Manifest {
            version: Version::new(1, 2, 3),
            notes: "Fixture release".into(),
            artifacts: BTreeMap::from([(
                "test-platform".into(),
                Artifact {
                    url: "package".into(),
                    size: payload.len() as u64,
                    sha256: hex::encode(digest),
                    signature: sign(&proof),
                },
            )]),
        };
        let payload = serde_json::to_vec(&manifest).unwrap();
        serde_json::to_vec(&SignedManifest {
            signature: sign(&payload),
            payload: STANDARD.encode(payload),
        })
        .unwrap()
    }

    #[tokio::test]
    async fn mirror_fallback_verifies_signed_manifest_and_rejects_tampered_package() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let package = b"fixture installer";
        let corrupt = b"fixture installeR";
        let key = SigningKey::from_bytes(&[11; 32]);
        let manifest = signed_fixture(package, &key);
        let trusted = Keys {
            ed25519: vec![key.verifying_key()],
            minisign: None,
        };
        let default = parse_url(&format!("http://{address}/failed/update.json")).unwrap();
        let mirror = parse_url(&format!("http://{address}/mirror/update.json")).unwrap();
        let updater = Updater::new(
            trusted,
            vec![default, mirror],
            Version::new(1, 0, 0),
            "test-platform".into(),
        )
        .unwrap();
        let server = tokio::spawn(async move {
            let mut downloads = 0;
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = [0u8; 4096];
                let size = stream.read(&mut buffer).await.unwrap();
                let first = buffer[..size]
                    .split(|&byte| byte == b'\r')
                    .next()
                    .unwrap_or_default();
                let status = if first.starts_with(b"GET /failed/") {
                    "503 Unavailable"
                } else {
                    "200 OK"
                };
                let contents: &[u8] = if first.starts_with(b"GET /mirror/update.json") {
                    &manifest
                } else if first.starts_with(b"GET /mirror/package") {
                    downloads += 1;
                    if downloads == 1 { package } else { corrupt }
                } else {
                    &[]
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    contents.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(contents).await.unwrap();
            }
        });
        let release = updater.check(false).await.unwrap().unwrap();
        assert_eq!(release.source, 1);
        assert_eq!(release.version, Version::new(1, 2, 3));
        let downloaded = updater.download(&release).await.unwrap();
        let staging = downloaded.directory.clone();
        assert_eq!(std::fs::read(staging.join("package")).unwrap(), package);
        drop(downloaded);
        assert!(!staging.exists());
        assert!(matches!(
            updater.download(&release).await,
            Err(Error::Integrity)
        ));
        server.abort();
    }

    #[tokio::test]
    async fn latest_release_exposes_notes_when_current_version_is_installed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let key = SigningKey::from_bytes(&[13; 32]);
        let manifest = signed_fixture(b"fixture installer", &key);
        let trusted = Keys {
            ed25519: vec![key.verifying_key()],
            minisign: None,
        };
        let feed = parse_url(&format!("http://{address}/update.json")).unwrap();
        let updater = Updater::new(
            trusted,
            vec![feed],
            Version::new(1, 2, 3),
            "test-platform".into(),
        )
        .unwrap();
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = [0u8; 4096];
                let size = stream.read(&mut buffer).await.unwrap();
                let first = buffer[..size]
                    .split(|&byte| byte == b'\r')
                    .next()
                    .unwrap_or_default();
                let contents: &[u8] = if first.starts_with(b"GET /update.json") {
                    &manifest
                } else {
                    &[]
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    contents.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(contents).await.unwrap();
            }
        });
        assert!(updater.check(false).await.unwrap().is_none());
        let latest = updater.latest_release(false).await.unwrap();
        assert_eq!(latest.version, Version::new(1, 2, 3));
        assert_eq!(latest.notes, "Fixture release");
        server.abort();
    }

    #[test]
    fn a_valid_checksum_cannot_replace_a_package_signature() {
        let key = SigningKey::from_bytes(&[23; 32]);
        let wrong_key = SigningKey::from_bytes(&[22; 32]);
        let trusted = Keys {
            ed25519: vec![key.verifying_key()],
            minisign: None,
        };
        let package = b"test";
        let mut manifest = parse_manifest(&trusted, &signed_fixture(package, &key)).unwrap();
        let artifact = manifest.artifacts.get_mut("test-platform").unwrap();
        artifact.signature =
            ReleaseSignature::Ed25519(STANDARD.encode(wrong_key.sign(package).to_bytes()));
        let area = tempfile::tempdir().unwrap();
        let filename = area.path().join("package");
        std::fs::write(&filename, package).unwrap();
        assert!(matches!(
            verify_file(&trusted, artifact, &filename),
            Err(Error::Signature)
        ));
        assert!(matches!(
            parse_manifest(&trusted, &signed_fixture(package, &wrong_key)),
            Err(Error::Signature)
        ));
    }
}
