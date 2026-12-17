use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use pipit_core::{
    SecretText, WebDavSyncConfig,
    cloud::{CloudDestination, CloudProvider},
};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{SyncError, SyncResult};
use crate::git_remote::GitRemote;
use crate::remote::{BoxFuture, RemoteBlobMeta, RemoteBlobStore, WebDavBlobStore, normalize_etag};

pub(crate) const MAX_BLOB: usize = 16 * 1024 * 1024;

#[derive(Default, Serialize, Deserialize)]
pub struct CloudCredentials {
    pub token: SecretText,
    pub s3_secret: SecretText,
}

pub fn cloud_remote(
    config: &CloudDestination,
    credentials: CloudCredentials,
) -> SyncResult<Arc<dyn RemoteBlobStore>> {
    validate_destination(config)?;
    if config.provider.is_git() {
        return Ok(Arc::new(GitRemote::new(config, &credentials.token)?));
    }
    if config.provider == CloudProvider::WebDav {
        return Ok(Arc::new(WebDavBlobStore::from_config(&WebDavSyncConfig {
            enabled: true,
            endpoint_url: config.endpoint.clone(),
            remote_filename: config.filename.clone(),
            username: config.username.clone(),
            password: credentials.token,
            ..Default::default()
        })?));
    }
    let base = secure_url(&config.endpoint)?;
    let client = Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(network)?;
    match config.provider {
        CloudProvider::S3 => {
            if config.bucket.is_empty()
                || config.region.is_empty()
                || credentials.token.is_empty()
                || credentials.s3_secret.is_empty()
            {
                return Err(SyncError::Config(
                    "S3 requires a bucket, region, access key ID and secret".into(),
                ));
            }
            if !config
                .region
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                || !config
                    .bucket
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
                || !credentials
                    .token
                    .expose()
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric())
            {
                return Err(SyncError::Config(
                    "Invalid S3 bucket, region or access key ID".into(),
                ));
            }
            Ok(Arc::new(S3Remote {
                url: route(&base, &[&config.bucket, &config.filename]),
                client,
                region: config.region.clone(),
                access: credentials.token,
                secret: credentials.s3_secret,
            }))
        }
        CloudProvider::Drive => {
            if credentials.token.is_empty() {
                return Err(SyncError::Config(
                    "An OAuth access token with the Drive appdata scope is required".into(),
                ));
            }
            Ok(Arc::new(DriveRemote {
                client,
                base,
                filename: config.filename.clone(),
                token: credentials.token,
            }))
        }
        _ => unreachable!(),
    }
}

pub fn validate_destination(config: &CloudDestination) -> SyncResult<()> {
    secure_url(&config.endpoint)?;
    let file = &config.filename;
    if file.is_empty()
        || file.len() > 128
        || file.starts_with('.')
        || !file
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
    {
        return Err(SyncError::Config(
            "Use a single container filename with letters, digits, dots, hyphens or underscores"
                .into(),
        ));
    }
    Ok(())
}

pub(crate) fn secure_url(input: &str) -> SyncResult<Url> {
    let address =
        Url::parse(input.trim()).map_err(|_| SyncError::Config("Invalid remote URL".into()))?;
    let local = address.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if !(address.scheme() == "https" || (local && address.scheme() == "http"))
        || address.host().is_none()
        || !address.username().is_empty()
        || address.password().is_some()
        || address.query().is_some()
        || address.fragment().is_some()
    {
        return Err(SyncError::Config(
            "Use an HTTPS endpoint without embedded credentials".into(),
        ));
    }
    Ok(address)
}

pub(crate) fn checked_container(bytes: &[u8]) -> SyncResult<()> {
    if bytes.len() > MAX_BLOB || !bytes.starts_with(crate::container::CONTAINER_MAGIC) {
        return Err(SyncError::Config(
            "Only encrypted PPTV containers up to 16 MiB can be synchronized".into(),
        ));
    }
    Ok(())
}

fn route(base: &Url, segments: &[&str]) -> Url {
    let mut url = base.clone();
    url.path_segments_mut()
        .expect("HTTP base URL")
        .pop_if_empty()
        .extend(segments);
    url
}

fn etag(response: &Response) -> Option<String> {
    response
        .headers()
        .get(header::ETAG)
        .and_then(|value| value.to_str().ok())
        .map(normalize_etag)
        .filter(|value| !value.is_empty())
}

fn conditional(request: RequestBuilder, expected: Option<String>) -> RequestBuilder {
    if let Some(tag) = expected {
        request.header(header::IF_MATCH, format!("\"{tag}\""))
    } else {
        request.header(header::IF_NONE_MATCH, "*")
    }
}

fn checked(response: Response) -> SyncResult<Response> {
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else if matches!(
        status,
        StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT
    ) {
        Err(SyncError::PreconditionFailed)
    } else {
        Err(SyncError::Remote(format!("Remote returned HTTP {status}")))
    }
}

async fn response_bytes(mut response: Response) -> SyncResult<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if bytes.len() + chunk.len() > MAX_BLOB {
            return Err(SyncError::Config(
                "Remote response exceeded the size limit".into(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn network(_: reqwest::Error) -> SyncError {
    SyncError::Remote("Remote network request failed or timed out".into())
}

struct S3Remote {
    url: Url,
    client: Client,
    region: String,
    access: SecretText,
    secret: SecretText,
}

impl S3Remote {
    fn signed(&self, method: Method, body: &[u8], now: DateTime<Utc>) -> RequestBuilder {
        let date = now.format("%Y%m%d").to_string();
        let timestamp = now.format("%Y%m%dT%H%M%SZ").to_string();
        let host = match self.url.port() {
            Some(port) => format!("{}:{port}", self.url.host_str().unwrap_or_default()),
            None => self.url.host_str().unwrap_or_default().to_owned(),
        };
        let payload = hex(&Sha256::digest(body));
        let names = "host;x-amz-content-sha256;x-amz-date";
        let canonical = format!(
            "{}\n{}\n\nhost:{host}\nx-amz-content-sha256:{payload}\nx-amz-date:{timestamp}\n\n{names}\n{payload}",
            method.as_str(),
            self.url.path()
        );
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let data = format!(
            "AWS4-HMAC-SHA256\n{timestamp}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let mut key = zeroize::Zeroizing::new(format!("AWS4{}", self.secret.expose()).into_bytes());
        for step in [&date, self.region.as_str(), "s3", "aws4_request"] {
            key = zeroize::Zeroizing::new(sign(&key, step.as_bytes()).to_vec());
        }
        let signature = hex(&sign(&key, data.as_bytes()));
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}",
            self.access.expose()
        );
        self.client
            .request(method, self.url.clone())
            .header(header::HOST, host)
            .header("x-amz-content-sha256", payload)
            .header("x-amz-date", timestamp)
            .header(header::AUTHORIZATION, auth)
    }
}

fn sign(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl RemoteBlobStore for S3Remote {
    fn head_meta(&self) -> BoxFuture<'_, SyncResult<RemoteBlobMeta>> {
        Box::pin(async move {
            let response = self
                .signed(Method::HEAD, b"", SystemTime::now().into())
                .send()
                .await
                .map_err(network)?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(RemoteBlobMeta {
                    exists: false,
                    etag: None,
                });
            }
            let response = checked(response)?;
            Ok(RemoteBlobMeta {
                exists: true,
                etag: etag(&response),
            })
        })
    }
    fn get_blob(&self) -> BoxFuture<'_, SyncResult<(Vec<u8>, Option<String>)>> {
        Box::pin(async move {
            let response = checked(
                self.signed(Method::GET, b"", SystemTime::now().into())
                    .send()
                    .await
                    .map_err(network)?,
            )?;
            let tag = etag(&response);
            let blob = response_bytes(response).await?;
            checked_container(&blob)?;
            Ok((blob, tag))
        })
    }
    fn put_blob(
        &self,
        bytes: Vec<u8>,
        expected: Option<String>,
    ) -> BoxFuture<'_, SyncResult<Option<String>>> {
        Box::pin(async move {
            checked_container(&bytes)?;
            let request = self
                .signed(Method::PUT, &bytes, SystemTime::now().into())
                .header(header::CONTENT_TYPE, "application/octet-stream");
            let response = checked(
                conditional(request, expected)
                    .body(bytes)
                    .send()
                    .await
                    .map_err(network)?,
            )?;
            Ok(etag(&response))
        })
    }
    fn test_connection(&self) -> BoxFuture<'_, SyncResult<()>> {
        Box::pin(async move { self.head_meta().await.map(|_| ()) })
    }
}

struct DriveRemote {
    client: Client,
    base: Url,
    filename: String,
    token: SecretText,
}

impl DriveRemote {
    fn auth(&self, request: RequestBuilder) -> RequestBuilder {
        request.bearer_auth(self.token.expose())
    }
    async fn file_id(&self) -> SyncResult<Option<String>> {
        let url = route(&self.base, &["drive", "v3", "files"]);
        let filter = format!("trashed = false and name = '{}'", self.filename);
        let request = self.auth(self.client.get(url)).query(&[
            ("q", filter.as_str()),
            ("spaces", "appDataFolder"),
            ("fields", "nextPageToken,files(id)"),
            ("pageSize", "2"),
        ]);
        let response = checked(request.send().await.map_err(network)?)?;
        let value: Value = serde_json::from_slice(&response_bytes(response).await?)
            .map_err(|_| SyncError::Remote("Invalid Drive file list".into()))?;
        let files = value["files"]
            .as_array()
            .ok_or_else(|| SyncError::Remote("Invalid Drive file list".into()))?;
        if files.len() > 1 || value["nextPageToken"].is_string() {
            return Err(SyncError::Config(
                "More than one Drive app-data file has this name".into(),
            ));
        }
        Ok(files
            .first()
            .and_then(|file| file["id"].as_str())
            .map(str::to_owned))
    }

    async fn metadata(&self, id: &str) -> SyncResult<Response> {
        let url = route(&self.base, &["drive", "v3", "files", id]);
        checked(
            self.auth(self.client.get(url))
                .query(&[("fields", "id,version")])
                .send()
                .await
                .map_err(network)?,
        )
    }
}

impl RemoteBlobStore for DriveRemote {
    fn head_meta(&self) -> BoxFuture<'_, SyncResult<RemoteBlobMeta>> {
        Box::pin(async move {
            match self.file_id().await? {
                None => Ok(RemoteBlobMeta {
                    exists: false,
                    etag: None,
                }),
                Some(id) => Ok(RemoteBlobMeta {
                    exists: true,
                    etag: etag(&self.metadata(&id).await?),
                }),
            }
        })
    }
    fn get_blob(&self) -> BoxFuture<'_, SyncResult<(Vec<u8>, Option<String>)>> {
        Box::pin(async move {
            let id = self
                .file_id()
                .await?
                .ok_or_else(|| SyncError::Remote("The Drive container does not exist".into()))?;
            let metadata = self.metadata(&id).await?;
            let tag = etag(&metadata);
            let url = route(&self.base, &["drive", "v3", "files", &id]);
            let mut request = self.auth(self.client.get(url)).query(&[("alt", "media")]);
            if let Some(tag) = &tag {
                request = request.header(header::IF_MATCH, format!("\"{tag}\""));
            }
            let response = checked(request.send().await.map_err(network)?)?;
            let bytes = response_bytes(response).await?;
            checked_container(&bytes)?;
            Ok((bytes, tag))
        })
    }
    fn put_blob(
        &self,
        bytes: Vec<u8>,
        expected: Option<String>,
    ) -> BoxFuture<'_, SyncResult<Option<String>>> {
        Box::pin(async move {
            checked_container(&bytes)?;
            let id = self.file_id().await?;
            let response = match (id.as_deref(), expected) {
                (Some(id), Some(tag)) => {
                    let url = route(&self.base, &["upload", "drive", "v3", "files", id]);
                    let request = self
                        .auth(self.client.patch(url))
                        .query(&[("uploadType", "media")])
                        .header(header::CONTENT_TYPE, "application/octet-stream")
                        .body(bytes);
                    checked(
                        conditional(request, Some(tag))
                            .send()
                            .await
                            .map_err(network)?,
                    )?
                }
                (None, None) => {
                    let url = route(&self.base, &["upload", "drive", "v3", "files"]);
                    let delimiter = format!("pipit-{}", Uuid::new_v4().simple());
                    let metadata = json!({"name":self.filename,"parents":["appDataFolder"]});
                    let mut body=format!("--{delimiter}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--{delimiter}\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes();
                    body.extend(bytes);
                    body.extend(format!("\r\n--{delimiter}--\r\n").as_bytes());
                    checked(
                        self.auth(self.client.post(url))
                            .query(&[("uploadType", "multipart")])
                            .header(
                                header::CONTENT_TYPE,
                                format!("multipart/related; boundary={delimiter}"),
                            )
                            .body(body)
                            .send()
                            .await
                            .map_err(network)?,
                    )?
                }
                _ => return Err(SyncError::PreconditionFailed),
            };
            if let Some(tag) = etag(&response) {
                return Ok(Some(tag));
            }
            let file: Value =
                serde_json::from_slice(&response_bytes(response).await?).unwrap_or_default();
            let id = file["id"]
                .as_str()
                .or(id.as_deref())
                .ok_or_else(|| SyncError::Remote("Drive did not return a file ID".into()))?;
            Ok(etag(&self.metadata(id).await?))
        })
    }
    fn test_connection(&self) -> BoxFuture<'_, SyncResult<()>> {
        Box::pin(async move { self.head_meta().await.map(|_| ()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    type Step = (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static [u8],
    );

    async fn fixture(steps: &[Step]) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let steps = steps.to_vec();
        let task = tokio::spawn(async move {
            for (request, header_expected, body_expected, status, response_body) in steps {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut first = String::new();
                stream.read_line(&mut first).await.unwrap();
                assert!(first.starts_with(request), "{first}");
                let mut headers = String::new();
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    assert!(!line.is_empty());
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        len = value.trim().parse().unwrap();
                    }
                    headers += &lower;
                }
                assert!(
                    headers.contains(header_expected),
                    "request missing expected header: {header_expected}"
                );
                if request.starts_with("PUT /bucket") {
                    assert!(
                        headers.contains("authorization: aws4-hmac-sha256 credential=fixturekey/")
                    );
                    assert!(headers.contains("x-amz-content-sha256: "));
                }
                let mut body = vec![0; len];
                stream.read_exact(&mut body).await.unwrap();
                assert!(String::from_utf8_lossy(&body).contains(body_expected));
                let mut stream = stream.into_inner();
                let response = format!(
                    "HTTP/1.1 {status}\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response_body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.write_all(response_body).await.unwrap();
            }
        });
        (endpoint, task)
    }

    #[tokio::test]
    async fn s3_uses_signed_conditional_writes_and_echoes_encrypted_bytes() {
        let bytes = b"PPTV encrypted fixture".to_vec();
        let (endpoint, server) = fixture(&[
            (
                "HEAD /bucket/vault.pipit ",
                "authorization: aws4-hmac-sha256",
                "",
                "404 Not Found",
                b"",
            ),
            (
                "PUT /bucket/vault.pipit ",
                "if-none-match: *",
                "PPTV",
                "200 OK",
                b"",
            ),
            (
                "GET /bucket/vault.pipit ",
                "x-amz-content-sha256:",
                "",
                "200 OK",
                b"PPTV encrypted fixture",
            ),
            (
                "PUT /bucket/vault.pipit ",
                "if-match: \"other\"",
                "PPTV",
                "412 Precondition Failed",
                b"",
            ),
        ])
        .await;
        let mut config = CloudDestination::for_provider(CloudProvider::S3);
        config.endpoint = endpoint;
        config.bucket = "bucket".into();
        let remote = cloud_remote(
            &config,
            CloudCredentials {
                token: SecretText::new("FIXTUREKEY"),
                s3_secret: SecretText::new("fixture-secret"),
            },
        )
        .unwrap();
        assert!(!remote.head_meta().await.unwrap().exists);
        assert_eq!(
            remote
                .put_blob(bytes.clone(), None)
                .await
                .unwrap()
                .as_deref(),
            Some("v1")
        );
        assert_eq!(remote.get_blob().await.unwrap().0, bytes);
        assert!(matches!(
            remote.put_blob(bytes, Some("other".into())).await,
            Err(SyncError::PreconditionFailed)
        ));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn drive_creates_an_encrypted_file_in_app_data_and_preserves_revision() {
        let (endpoint, server) = fixture(&[
            (
                "GET /drive/v3/files?",
                "authorization: bearer fixture",
                "",
                "200 OK",
                br#"{"files":[]}"#,
            ),
            (
                "POST /upload/drive/v3/files?uploadType=multipart ",
                "content-type: multipart/related",
                "\"parents\":[\"appDataFolder\"]",
                "200 OK",
                br#"{"id":"abc"}"#,
            ),
            (
                "GET /drive/v3/files?",
                "authorization: bearer fixture",
                "",
                "200 OK",
                br#"{"files":[{"id":"abc"}]}"#,
            ),
            (
                "GET /drive/v3/files/abc?",
                "authorization: bearer fixture",
                "",
                "200 OK",
                br#"{"id":"abc","version":"1"}"#,
            ),
            (
                "GET /drive/v3/files/abc?alt=media ",
                "if-match: \"v1\"",
                "",
                "200 OK",
                b"PPTV encrypted fixture",
            ),
        ])
        .await;
        let mut config = CloudDestination::for_provider(CloudProvider::Drive);
        config.endpoint = endpoint;
        let remote = cloud_remote(
            &config,
            CloudCredentials {
                token: SecretText::new("fixture"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            remote
                .put_blob(b"PPTV encrypted fixture".to_vec(), None)
                .await
                .unwrap()
                .as_deref(),
            Some("v1")
        );
        assert_eq!(
            remote.get_blob().await.unwrap(),
            (b"PPTV encrypted fixture".to_vec(), Some("v1".into()))
        );
        server.await.unwrap();
    }
}
