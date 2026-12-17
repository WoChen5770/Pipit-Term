use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use pipit_core::{
    SecretText,
    cloud::{CloudDestination, CloudProvider},
};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use zeroize::Zeroizing;

use crate::cloud_remote::{MAX_BLOB, checked_container, secure_url};
use crate::error::{SyncError, SyncResult};
use crate::remote::{BoxFuture, RemoteBlobMeta, RemoteBlobStore};

pub struct GitRemote {
    url: String,
    branch: String,
    file: String,
    authorization: SecretText,
}

struct Checkout {
    directory: tempfile::TempDir,
    branch: String,
    head: Option<String>,
    file_exists: bool,
}

impl GitRemote {
    pub fn new(config: &CloudDestination, token: &SecretText) -> SyncResult<Self> {
        crate::cloud_remote::validate_destination(config)?;
        let url = secure_url(&config.endpoint)?;
        let branch = config.branch.trim();
        if !branch.is_empty() {
            validate_branch_name(branch)?;
        }
        let account = if !config.username.trim().is_empty() {
            config.username.trim()
        } else if config.provider == CloudProvider::GitLab {
            "oauth2"
        } else {
            "x-access-token"
        };
        if account.contains(':') || account.chars().any(char::is_control) || token.is_empty() {
            return Err(SyncError::Config(
                "A Git account and access token are required".into(),
            ));
        }
        let plain = Zeroizing::new(format!("{account}:{}", token.expose()));
        let encoded = Zeroizing::new(STANDARD.encode(plain.as_bytes()));
        Ok(Self {
            url: url.to_string(),
            branch: branch.to_owned(),
            file: config.filename.clone(),
            authorization: SecretText::new(format!("Authorization: Basic {}", encoded.as_str())),
        })
    }

    async fn run(
        &self,
        directory: &Path,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> SyncResult<Output> {
        let mut command = Command::new("git");
        // Isolate hooks, user credential helpers and trace output from the desktop app.
        let config_key = format!("http.{}.extraHeader", self.url);
        command
            .current_dir(directory)
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_SSH_COMMAND")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", directory.join("empty-global-config"))
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", config_key)
            .env("GIT_CONFIG_VALUE_0", self.authorization.expose())
            .env("GIT_TRACE", "0")
            .env("GIT_TRACE2", "0")
            .env("GIT_TRACE2_EVENT", "0")
            .env("GIT_TRACE2_PERF", "0")
            .env("GIT_TRACE_CURL", "0")
            .env("GIT_TRACE_PACKET", "0")
            .env_remove("GIT_CURL_VERBOSE")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "Never")
            .args([
                "-c",
                "http.followRedirects=false",
                "-c",
                "credential.helper=",
                "-c",
                "protocol.ext.allow=never",
            ])
            .args(args)
            .kill_on_drop(true)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut child = command.spawn().map_err(|_| {
            SyncError::Config("Git must be available on PATH for repository sync".into())
        })?;
        tokio::time::timeout(Duration::from_secs(45), async {
            if let Some(bytes) = input {
                let mut stdin = child.stdin.take().ok_or_else(remote_error)?;
                stdin.write_all(bytes).await.map_err(|_| remote_error())?;
                stdin.shutdown().await.map_err(|_| remote_error())?;
            }
            child.wait_with_output().await.map_err(|_| remote_error())
        })
        .await
        .map_err(|_| SyncError::Remote("Git transport timed out".into()))?
    }

    async fn checkout(&self) -> SyncResult<Checkout> {
        let directory = tempfile::tempdir().map_err(|_| remote_error())?;
        let dir = directory.path();
        checked(
            self.run(dir, &["init", "--bare", "--quiet", "--template="], None)
                .await?,
        )?;
        let branch = if self.branch.is_empty() {
            let observed = checked(
                self.run(dir, &["ls-remote", "--symref", &self.url, "HEAD"], None)
                    .await?,
            )?;
            let detected = String::from_utf8_lossy(&observed.stdout)
                .lines()
                .find_map(|line| {
                    line.strip_prefix("ref: refs/heads/")
                        .and_then(|refname| refname.strip_suffix("\tHEAD"))
                })
                .unwrap_or("main")
                .to_owned();
            validate_branch_name(&detected)?;
            detected
        } else {
            self.branch.clone()
        };
        let reference = format!("refs/heads/{branch}");
        let observed = checked(
            self.run(dir, &["ls-remote", "--heads", &self.url, &reference], None)
                .await?,
        )?;
        if observed.stdout.is_empty() {
            return Ok(Checkout {
                directory,
                branch,
                head: None,
                file_exists: false,
            });
        }
        checked(
            self.run(
                dir,
                &[
                    "fetch",
                    "--quiet",
                    "--depth=1",
                    "--no-tags",
                    "--no-recurse-submodules",
                    &self.url,
                    &reference,
                ],
                None,
            )
            .await?,
        )?;
        let head = oid(checked(
            self.run(dir, &["rev-parse", "FETCH_HEAD"], None).await?,
        )?)?;
        let path = format!("{head}:{}", self.file);
        let info = self.run(dir, &["cat-file", "-t", &path], None).await?;
        let file_exists = info.status.success() && info.stdout == b"blob\n";
        Ok(Checkout {
            directory,
            branch,
            head: Some(head),
            file_exists,
        })
    }

    async fn get(&self) -> SyncResult<(Vec<u8>, Option<String>)> {
        let checkout = self.checkout().await?;
        if !checkout.file_exists {
            return Err(SyncError::Remote(
                "The repository has no encrypted container".into(),
            ));
        }
        let head = checkout.head.as_deref().ok_or_else(remote_error)?;
        let path = format!("{head}:{}", self.file);
        let directory = checkout.directory.path();
        let size = checked(
            self.run(directory, &["cat-file", "-s", &path], None)
                .await?,
        )?;
        let len = String::from_utf8_lossy(&size.stdout)
            .trim()
            .parse::<usize>()
            .map_err(|_| remote_error())?;
        if len > MAX_BLOB {
            return Err(SyncError::Config(
                "The encrypted container exceeds 16 MiB".into(),
            ));
        }
        let contents = checked(
            self.run(directory, &["cat-file", "blob", &path], None)
                .await?,
        )?
        .stdout;
        checked_container(&contents)?;
        Ok((contents, checkout.head))
    }

    async fn put(&self, bytes: Vec<u8>, expected: Option<String>) -> SyncResult<Option<String>> {
        checked_container(&bytes)?;
        let checkout = self.checkout().await?;
        if checkout.head != expected {
            return Err(SyncError::PreconditionFailed);
        }
        let directory = checkout.directory.path();
        if let Some(head) = &checkout.head {
            checked(self.run(directory, &["read-tree", head], None).await?)?;
        }
        let object = oid(checked(
            self.run(directory, &["hash-object", "-w", "--stdin"], Some(&bytes))
                .await?,
        )?)?;
        let index_record = format!("100644,{object},{}", self.file);
        checked(
            self.run(
                directory,
                &["update-index", "--add", "--cacheinfo", &index_record],
                None,
            )
            .await?,
        )?;
        let tree = oid(checked(self.run(directory, &["write-tree"], None).await?)?)?;
        let mut args = vec![
            "-c",
            "user.name=Pipit Term",
            "-c",
            "user.email=pipit-term@localhost",
            "commit-tree",
            &tree,
            "-m",
            "Update encrypted Pipit Term container",
        ];
        if let Some(parent) = &checkout.head {
            args.extend(["-p", parent.as_str()]);
        }
        let commit = oid(checked(self.run(directory, &args, None).await?)?)?;
        let branch = format!("refs/heads/{}", checkout.branch);
        let lease = format!(
            "--force-with-lease={branch}:{}",
            expected.unwrap_or_default()
        );
        let refspec = format!("{commit}:{branch}");
        let push = self
            .run(
                directory,
                &["push", "--porcelain", &lease, &self.url, &refspec],
                None,
            )
            .await?;
        if !push.status.success() {
            let stdout = String::from_utf8_lossy(&push.stdout);
            if stdout.contains("[rejected]") || stdout.contains("stale info") {
                return Err(SyncError::PreconditionFailed);
            }
            return Err(remote_error());
        }
        Ok(Some(commit))
    }
}

impl RemoteBlobStore for GitRemote {
    fn head_meta(&self) -> BoxFuture<'_, SyncResult<RemoteBlobMeta>> {
        Box::pin(async move {
            let checkout = self.checkout().await?;
            Ok(RemoteBlobMeta {
                exists: checkout.file_exists,
                etag: checkout.head,
            })
        })
    }
    fn get_blob(&self) -> BoxFuture<'_, SyncResult<(Vec<u8>, Option<String>)>> {
        Box::pin(self.get())
    }
    fn put_blob(
        &self,
        bytes: Vec<u8>,
        expected: Option<String>,
    ) -> BoxFuture<'_, SyncResult<Option<String>>> {
        Box::pin(self.put(bytes, expected))
    }
    fn test_connection(&self) -> BoxFuture<'_, SyncResult<()>> {
        Box::pin(async move { self.head_meta().await.map(|_| ()) })
    }
}

fn validate_branch_name(branch: &str) -> SyncResult<()> {
    if branch.is_empty()
        || !branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
        || branch.starts_with(['-', '/', '.'])
        || branch.ends_with(['.', '/'])
        || branch.contains("..")
        || branch.contains("//")
        || branch
            .split('/')
            .any(|component| component.ends_with(".lock"))
    {
        return Err(SyncError::Config("Invalid Git branch name".into()));
    }
    Ok(())
}

fn checked(output: Output) -> SyncResult<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(remote_error())
    }
}

fn remote_error() -> SyncError {
    SyncError::Remote("Git repository access failed".into())
}

fn oid(output: Output) -> SyncResult<String> {
    let value = String::from_utf8_lossy(&output.stdout);
    let value = value.trim();
    if matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(value.to_owned())
    } else {
        Err(remote_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bare_git_ref_preserves_revision_history_and_rejects_stale_writes() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("test.git");
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet", "--bare"])
                .arg(&repo)
                .status()
                .unwrap()
                .success()
        );
        let remote = GitRemote {
            url: repo.to_string_lossy().into_owned(),
            branch: "main".into(),
            file: "vault.pipit".into(),
            authorization: SecretText::default(),
        };
        assert!(!remote.head_meta().await.unwrap().exists);
        let old = remote
            .put_blob(b"PPTV fixture ciphertext 1".to_vec(), None)
            .await
            .unwrap();
        let new = remote
            .put_blob(b"PPTV fixture ciphertext 2".to_vec(), old.clone())
            .await
            .unwrap();
        assert_ne!(new, old);
        assert!(matches!(
            remote
                .put_blob(b"PPTV stale ciphertext".to_vec(), old)
                .await,
            Err(SyncError::PreconditionFailed)
        ));
        assert_eq!(
            remote.get_blob().await.unwrap(),
            (b"PPTV fixture ciphertext 2".to_vec(), new)
        );
    }
}
