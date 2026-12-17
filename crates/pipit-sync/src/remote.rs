use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use pipit_core::WebDavSyncConfig;
use reqwest::{Client, Method, RequestBuilder, StatusCode, header};

use crate::error::{SyncError, SyncResult};

/// Metadata returned by a remote ETag probe (`HEAD` / `PROPFIND Depth: 0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBlobMeta {
    pub exists: bool,
    pub etag: Option<String>,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Pluggable remote blob storage trait (WebDAV in Wave 3; extensible to S3/Gist/Drive later).
pub trait RemoteBlobStore: Send + Sync {
    fn head_meta(&self) -> BoxFuture<'_, SyncResult<RemoteBlobMeta>>;
    fn get_blob(&self) -> BoxFuture<'_, SyncResult<(Vec<u8>, Option<String>)>>;
    fn put_blob(
        &self,
        bytes: Vec<u8>,
        if_match: Option<String>,
    ) -> BoxFuture<'_, SyncResult<Option<String>>>;
    fn test_connection(&self) -> BoxFuture<'_, SyncResult<()>>;
}

/// WebDAV client powered by `reqwest` (`rustls-tls`) handling provider quirks
/// (`PROPFIND Depth: 0` fallback, `If-Match` HTTP 412, and low request count).
/// Weak ETags are retained for reads but rejected for conditional updates.
pub struct WebDavBlobStore {
    client: Client,
    folder_url: String,
    file_url: String,
    username: String,
    password: pipit_core::SecretText,
}

impl WebDavBlobStore {
    pub fn from_config(cfg: &WebDavSyncConfig) -> SyncResult<Self> {
        let base = cfg.endpoint_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return Err(SyncError::Config(
                "WebDAV endpoint URL is empty".to_string(),
            ));
        }
        crate::cloud_remote::secure_url(base)?;
        let filename = cfg.remote_filename.trim().trim_start_matches('/');
        if filename.is_empty()
            || filename.len() > 128
            || filename.starts_with('.')
            || filename.contains('/')
            || filename.contains('\\')
            || filename.contains("..")
            || filename.chars().any(char::is_control)
        {
            return Err(SyncError::Config("invalid remote filename".to_string()));
        }
        let client = Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| SyncError::Remote(format!("build HTTP client: {e}")))?;

        Ok(Self {
            client,
            folder_url: format!("{base}/"),
            file_url: format!("{base}/{filename}"),
            username: cfg.username.clone(),
            password: cfg.password.clone(),
        })
    }

    async fn head_meta_inner(&self) -> SyncResult<RemoteBlobMeta> {
        let resp = self
            .client
            .head(&self.file_url)
            .basic_auth(&self.username, Some(self.password.expose()))
            .send()
            .await
            .map_err(|e| SyncError::Remote(format!("HEAD failed: {e}")))?;

        match resp.status() {
            StatusCode::NOT_FOUND => Ok(RemoteBlobMeta {
                exists: false,
                etag: None,
            }),
            status if status.is_success() => {
                if let Some(etag) = extract_etag(resp.headers()) {
                    return Ok(RemoteBlobMeta {
                        exists: true,
                        etag: Some(etag),
                    });
                }
                // Fallback to PROPFIND Depth: 0 for WebDAV servers omitting ETag on HEAD.
                let prop_etag = self.propfind_etag().await.ok().flatten();
                Ok(RemoteBlobMeta {
                    exists: true,
                    etag: prop_etag,
                })
            }
            status => Err(SyncError::Remote(format!("HEAD returned HTTP {status}"))),
        }
    }

    async fn propfind_etag(&self) -> SyncResult<Option<String>> {
        const MAX_PROPFIND_BYTES: usize = 64 * 1024;
        let method = Method::from_bytes(b"PROPFIND").expect("valid PROPFIND method");
        let mut resp = self
            .client
            .request(method, &self.file_url)
            .basic_auth(&self.username, Some(self.password.expose()))
            .header("Depth", "0")
            .header(header::CONTENT_TYPE, "application/xml")
            .body(
                r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:getetag/></d:prop></d:propfind>"#,
            )
            .send()
            .await
            .map_err(|e| SyncError::Remote(format!("PROPFIND failed: {e}")))?;

        if !resp.status().is_success() {
            return Ok(None);
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| SyncError::Remote(format!("read PROPFIND body: {e}")))?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_PROPFIND_BYTES {
                return Ok(None);
            }
            buf.extend_from_slice(&chunk);
        }
        let body = String::from_utf8_lossy(&buf);
        Ok(extract_xml_etag(&body))
    }

    async fn ensure_folder(&self) -> SyncResult<()> {
        let response = self
            .client
            .head(&self.folder_url)
            .basic_auth(&self.username, Some(self.password.expose()))
            .send()
            .await
            .map_err(|_| SyncError::Remote("WebDAV folder HEAD failed or timed out".into()))?;
        match response.status() {
            status if status.is_success() => return Ok(()),
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => {}
            status => {
                return Err(SyncError::Remote(format!(
                    "WebDAV folder HEAD returned HTTP {status}"
                )));
            }
        }
        let method = Method::from_bytes(b"MKCOL").expect("valid MKCOL method");
        let response = self
            .client
            .request(method, &self.folder_url)
            .basic_auth(&self.username, Some(self.password.expose()))
            .send()
            .await
            .map_err(|_| SyncError::Remote("WebDAV folder MKCOL failed or timed out".into()))?;
        // MKCOL returns 405 when the collection already exists, including when
        // another device created it after our HEAD probe.
        match response.status() {
            status if status.is_success() || status == StatusCode::METHOD_NOT_ALLOWED => Ok(()),
            status => Err(SyncError::Remote(format!(
                "WebDAV folder MKCOL returned HTTP {status}"
            ))),
        }
    }
}

impl RemoteBlobStore for WebDavBlobStore {
    fn head_meta(&self) -> Pin<Box<dyn Future<Output = SyncResult<RemoteBlobMeta>> + Send + '_>> {
        Box::pin(self.head_meta_inner())
    }

    fn get_blob(
        &self,
    ) -> Pin<Box<dyn Future<Output = SyncResult<(Vec<u8>, Option<String>)>> + Send + '_>> {
        Box::pin(async move {
            let mut resp = self
                .client
                .get(&self.file_url)
                .basic_auth(&self.username, Some(self.password.expose()))
                .send()
                .await
                .map_err(|e| SyncError::Remote(format!("GET failed: {e}")))?;

            if !resp.status().is_success() {
                return Err(SyncError::Remote(format!(
                    "GET returned HTTP {}",
                    resp.status()
                )));
            }
            let etag = extract_etag(resp.headers());
            let mut bytes = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| SyncError::Remote(format!("read GET body: {e}")))?
            {
                if bytes.len().saturating_add(chunk.len()) > crate::cloud_remote::MAX_BLOB {
                    return Err(SyncError::Config(
                        "Remote response exceeded the size limit".to_string(),
                    ));
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok((bytes, etag))
        })
    }

    fn put_blob(
        &self,
        bytes: Vec<u8>,
        if_match: Option<String>,
    ) -> Pin<Box<dyn Future<Output = SyncResult<Option<String>>> + Send + '_>> {
        Box::pin(async move {
            crate::cloud_remote::checked_container(&bytes)?;
            let req = self
                .client
                .put(&self.file_url)
                .basic_auth(&self.username, Some(self.password.expose()))
                .header(header::CONTENT_TYPE, "application/octet-stream");

            let req = conditional_webdav_request(req, if_match.as_deref())?;
            if if_match.is_none() {
                self.ensure_folder().await?;
            }

            let resp = req
                .body(bytes)
                .send()
                .await
                .map_err(|e| SyncError::Remote(format!("PUT failed: {e}")))?;

            if matches!(
                resp.status(),
                StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT
            ) {
                return Err(SyncError::PreconditionFailed);
            }
            if !resp.status().is_success() {
                return Err(SyncError::Remote(format!(
                    "PUT returned HTTP {}",
                    resp.status()
                )));
            }
            let new_etag = extract_etag(resp.headers());
            Ok(new_etag)
        })
    }

    fn test_connection(&self) -> Pin<Box<dyn Future<Output = SyncResult<()>> + Send + '_>> {
        Box::pin(async move {
            self.ensure_folder().await?;
            let _ = self.head_meta_inner().await?;
            Ok(())
        })
    }
}

/// Legacy opaque-tag normalization shared by the other cloud backends.
/// This discards validator strength; WebDAV uses `normalize_webdav_etag` instead.
pub fn normalize_etag(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_weak = trimmed.strip_prefix("W/").unwrap_or(trimmed);
    without_weak
        .trim_matches('"')
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .collect()
}

/// Keep the complete validator, including its weak marker and quotes.
/// Accept legacy unquoted strong tags without changing their opaque value.
fn normalize_webdav_etag(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let (weak, value) = match raw.strip_prefix("W/") {
        Some(value) => (true, value),
        None => (false, raw),
    };
    let opaque = if let Some(quoted) = value.strip_prefix('"') {
        quoted.strip_suffix('"')?
    } else {
        if value.is_empty() {
            return None;
        }
        value
    };
    if opaque
        .bytes()
        .any(|byte| byte < 0x21 || matches!(byte, b'"' | 0x7f))
    {
        return None;
    }
    let prefix = if weak { "W/" } else { "" };
    Some(format!("{prefix}\"{opaque}\""))
}

fn conditional_webdav_request(
    request: RequestBuilder,
    expected: Option<&str>,
) -> SyncResult<RequestBuilder> {
    let Some(expected) = expected else {
        return Ok(request.header(header::IF_NONE_MATCH, "*"));
    };
    let etag = normalize_webdav_etag(expected).ok_or_else(|| {
        SyncError::Config("WebDAV conditional updates require a valid strong ETag".into())
    })?;
    if etag.starts_with("W/") {
        return Err(SyncError::Config(
            "WebDAV supplied a weak ETag; conditional updates require a strong ETag".into(),
        ));
    }
    Ok(request.header(header::IF_MATCH, etag))
}

fn extract_etag(headers: &header::HeaderMap) -> Option<String> {
    headers
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .and_then(normalize_webdav_etag)
}

fn extract_xml_etag(xml: &str) -> Option<String> {
    // The PROPFIND body is bounded before reaching this scanner. Track namespace
    // scopes and real start/end tags; do not resolve DTDs or external entities.
    let mut elements: Vec<(&str, Vec<(&str, String)>)> = Vec::new();
    let mut remaining = xml;
    while let Some(start) = remaining.find('<') {
        let markup = &remaining[start..];
        if let Some(comment) = markup.strip_prefix("<!--") {
            remaining = comment.split_once("-->")?.1;
            continue;
        }
        if let Some(cdata) = markup.strip_prefix("<![CDATA[") {
            remaining = cdata.split_once("]]>")?.1;
            continue;
        }
        if let Some(instruction) = markup.strip_prefix("<?") {
            remaining = instruction.split_once("?>")?.1;
            continue;
        }
        if markup.starts_with("<!") {
            return None;
        }
        let end = xml_tag_end(&markup[1..])? + 1;
        let tag = markup[1..end].trim_end();
        remaining = &markup[end + 1..];
        if let Some(closing) = tag.strip_prefix('/') {
            let (opening, _) = elements.pop()?;
            if opening != closing.trim_end() {
                return None;
            }
            continue;
        }
        let (tag, self_closing) = match tag.strip_suffix('/') {
            Some(tag) => (tag.trim_end(), true),
            None => (tag, false),
        };
        let name_end = tag.find(char::is_whitespace).unwrap_or(tag.len());
        let name = &tag[..name_end];
        if name.is_empty() {
            return None;
        }
        elements.push((name, xml_namespace_declarations(&tag[name_end..])?));
        let (prefix, local) = name.rsplit_once(':').unwrap_or(("", name));
        let namespace = elements
            .iter()
            .rev()
            .flat_map(|(_, declarations)| declarations.iter().rev())
            .find_map(|(declared, uri)| (*declared == prefix).then_some(uri.as_str()));
        if !self_closing && local == "getetag" && namespace == Some("DAV:") {
            let text_end = remaining.find('<')?;
            let closing = &remaining[text_end + 1..];
            let closing_end = xml_tag_end(closing)?;
            if closing[..closing_end].trim_end().strip_prefix('/') == Some(name) {
                let text = unescape_xml_text(&remaining[..text_end])?;
                if let Some(etag) = normalize_webdav_etag(&text) {
                    return Some(etag);
                }
            }
        }
        if self_closing {
            elements.pop();
        }
    }
    None
}

fn xml_tag_end(text: &str) -> Option<usize> {
    let mut quote = None;
    for (index, ch) in text.char_indices() {
        match quote {
            Some(opening) if ch == opening => quote = None,
            Some(_) => {}
            None if matches!(ch, '\'' | '"') => quote = Some(ch),
            None if ch == '>' => return Some(index),
            None => {}
        }
    }
    None
}

fn xml_namespace_declarations(mut attributes: &str) -> Option<Vec<(&str, String)>> {
    let mut declarations = Vec::new();
    attributes = attributes.trim_start();
    while !attributes.is_empty() {
        let name_end = attributes
            .find(|ch: char| ch.is_whitespace() || ch == '=')
            .unwrap_or(attributes.len());
        let (name, tail) = attributes.split_at(name_end);
        if name.is_empty() {
            return None;
        }
        let tail = tail.trim_start().strip_prefix('=')?.trim_start();
        let quote = tail.chars().next()?;
        if !matches!(quote, '\'' | '"') {
            return None;
        }
        let quoted = &tail[1..];
        let value_end = quoted.find(quote)?;
        let value = &quoted[..value_end];
        attributes = &quoted[value_end + 1..];
        if attributes
            .chars()
            .next()
            .is_some_and(|ch| !ch.is_whitespace())
        {
            return None;
        }
        let prefix = if name == "xmlns" {
            Some("")
        } else {
            name.strip_prefix("xmlns:")
        };
        if let Some(prefix) = prefix {
            declarations.push((prefix, unescape_xml_text(value)?));
        }
        attributes = attributes.trim_start();
    }
    Some(declarations)
}

fn unescape_xml_text(mut text: &str) -> Option<String> {
    let mut decoded = String::with_capacity(text.len());
    while let Some(start) = text.find('&') {
        decoded.push_str(&text[..start]);
        let (entity, remaining) = text[start + 1..].split_once(';')?;
        let ch = match entity {
            "quot" => '"',
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "apos" => '\'',
            _ => {
                let number = entity.strip_prefix('#')?;
                let codepoint = match number.strip_prefix('x') {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => number.parse().ok()?,
                };
                char::from_u32(codepoint)?
            }
        };
        decoded.push(ch);
        text = remaining;
    }
    decoded.push_str(text);
    Some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    async fn folder_fixture(
        steps: &[(&'static str, &'static str)],
    ) -> (WebDavBlobStore, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = format!("http://{}/sync", listener.local_addr().unwrap());
        let steps = steps.to_vec();
        let server = tokio::spawn(async move {
            let mut saved = Vec::new();
            for (expected_request, status) in steps {
                let (stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
                    .await
                    .expect("expected WebDAV request did not arrive")
                    .unwrap();
                let mut stream = BufReader::new(stream);
                let mut request = String::new();
                stream.read_line(&mut request).await.unwrap();
                assert_eq!(request.trim_end(), expected_request);
                let mut headers = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    assert!(!line.is_empty());
                    let line = line.to_ascii_lowercase();
                    if let Some(value) = line.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    headers.push_str(&line);
                }
                let mut body = vec![0; length];
                stream.read_exact(&mut body).await.unwrap();
                if expected_request.starts_with("PUT ") {
                    assert!(headers.contains("if-none-match: *\r\n"));
                    assert!(!headers.contains("if-match:"));
                    assert!(body.starts_with(b"PPTV"));
                    saved = body;
                } else {
                    assert!(body.is_empty());
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nETag: \"v1\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream
                    .into_inner()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(100), listener.accept())
                    .await
                    .is_err(),
                "unexpected request after the WebDAV fixture completed"
            );
            saved
        });
        let mut remote = WebDavBlobStore::from_config(&WebDavSyncConfig {
            endpoint_url: endpoint,
            ..Default::default()
        })
        .unwrap();
        remote.client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        (remote, server)
    }

    #[tokio::test]
    async fn first_webdav_put_creates_missing_folder_without_a_connection_test() {
        let (remote, server) = folder_fixture(&[
            ("HEAD /sync/ HTTP/1.1", "404 Not Found"),
            ("MKCOL /sync/ HTTP/1.1", "201 Created"),
            ("PUT /sync/vault.pipit HTTP/1.1", "201 Created"),
        ])
        .await;
        let bytes = b"PPTV first encrypted fixture".to_vec();
        assert_eq!(
            remote
                .put_blob(bytes.clone(), None)
                .await
                .unwrap()
                .as_deref(),
            Some("\"v1\"")
        );
        assert_eq!(server.await.unwrap(), bytes);
    }

    #[tokio::test]
    async fn webdav_folder_conflicts_prevent_uploads() {
        let cases: &[&[(&str, &str)]] = &[
            &[("HEAD /sync/ HTTP/1.1", "409 Conflict")],
            &[
                ("HEAD /sync/ HTTP/1.1", "404 Not Found"),
                ("MKCOL /sync/ HTTP/1.1", "409 Conflict"),
            ],
        ];
        for steps in cases {
            let (remote, server) = folder_fixture(steps).await;
            let result = remote.put_blob(b"PPTV fixture".to_vec(), None).await;
            match result {
                Err(SyncError::Remote(message)) => {
                    assert!(message.contains("WebDAV folder"));
                    assert!(message.contains("409"));
                }
                _ => panic!("folder conflicts must stop the PUT"),
            }
            assert!(server.await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn webdav_existing_folders_allow_conditional_creation() {
        let cases: &[&[(&str, &str)]] = &[
            &[
                ("HEAD /sync/ HTTP/1.1", "200 OK"),
                ("PUT /sync/vault.pipit HTTP/1.1", "201 Created"),
            ],
            &[
                ("HEAD /sync/ HTTP/1.1", "405 Method Not Allowed"),
                ("MKCOL /sync/ HTTP/1.1", "405 Method Not Allowed"),
                ("PUT /sync/vault.pipit HTTP/1.1", "201 Created"),
            ],
        ];
        for steps in cases {
            let (remote, server) = folder_fixture(steps).await;
            let bytes = b"PPTV fixture".to_vec();
            remote.put_blob(bytes.clone(), None).await.unwrap();
            assert_eq!(server.await.unwrap(), bytes);
        }
    }

    #[test]
    fn propfind_accepts_dav_namespaces_and_attributes_on_opening_tags() {
        let fixtures = [
            r#"<?xml version="1.0"?><D:multistatus xmlns:D="DAV:"><D:response><D:propstat><D:prop><D:getetag xml:space="preserve" note="a > b">&quot;v1&quot;</D:getetag></D:prop></D:propstat></D:response></D:multistatus>"#,
            r#"<getetag xmlns="DAV:" note='a > b'>&#34;v1&#x22;</getetag>"#,
            r#"<custom:getetag xmlns:custom = 'DAV:' note="ok">"v1"</custom:getetag >"#,
            r#"<multistatus xmlns="DAV:"><response><prop><getetag>"v1"</getetag></prop></response></multistatus>"#,
        ];
        for xml in fixtures {
            assert_eq!(extract_xml_etag(xml).as_deref(), Some("\"v1\""), "{xml}");
        }
    }

    #[test]
    fn propfind_does_not_use_closing_tags_or_markup_as_opening_elements() {
        let fixtures = [
            r#"</D:getetag>&quot;not-an-etag&quot;<D:other/>"#,
            r#"<prop xmlns="DAV:"><getetag/></prop>"#,
            r#"<prop xmlns="DAV:"><!-- <getetag>"wrong"</getetag> --></prop>"#,
            r#"<prop xmlns="DAV:"><![CDATA[<getetag>"wrong"</getetag>]]></prop>"#,
            r#"<getetag xmlns="DAV:">"wrong"</other>"#,
            r#"<getetag-extra xmlns="DAV:">"wrong"</getetag-extra>"#,
            r#"<D:getetag xmlns:D="urn:other">"wrong"</D:getetag>"#,
        ];
        for xml in fixtures {
            assert_eq!(extract_xml_etag(xml), None, "{xml}");
        }
        let xml = r#"<D:prop xmlns:D="DAV:"><!-- <D:getetag>"wrong"</D:getetag> --><D:getetag/> <D:getetag>"right"</D:getetag></D:prop>"#;
        assert_eq!(extract_xml_etag(xml).as_deref(), Some("\"right\""));
    }

    #[test]
    fn propfind_respects_namespace_scopes_and_unescapes_etag_text_once() {
        let xml = r#"<D:prop xmlns:D="DAV:"><D:prop xmlns:D="urn:other"><D:getetag>"wrong"</D:getetag></D:prop><D:getetag>&quot;a&amp;quot;b&#45;c&quot;</D:getetag></D:prop>"#;
        assert_eq!(extract_xml_etag(xml).as_deref(), Some("\"a&quot;b-c\""));
        let weak = r#"<getetag xmlns="DAV:"> W/&quot;v1&quot; </getetag>"#;
        assert_eq!(extract_xml_etag(weak).as_deref(), Some("W/\"v1\""));
    }

    #[test]
    fn webdav_header_etags_keep_strength_and_reject_invalid_opaque_values() {
        for (raw, expected) in [
            ("\"v1\"", "\"v1\""),
            (" W/\"v1\" ", "W/\"v1\""),
            ("\"W/v1\"", "\"W/v1\""),
        ] {
            let mut headers = header::HeaderMap::new();
            headers.insert(header::ETAG, header::HeaderValue::from_str(raw).unwrap());
            assert_eq!(extract_etag(&headers).as_deref(), Some(expected));
        }
        for invalid in ["", "W/", "\"v\"1\"", "\"v\r\n1\"", "\"v 1\""] {
            assert_eq!(normalize_webdav_etag(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn webdav_put_always_uses_a_condition_and_rejects_weak_updates() {
        let client = Client::new();
        let url = "https://dav.example.test/vault.pipit";
        let create = conditional_webdav_request(client.put(url), None)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(create.headers()[header::IF_NONE_MATCH], "*");
        assert!(!create.headers().contains_key(header::IF_MATCH));
        for expected in ["v1", "\"v1\"", "\"W/v1\""] {
            let update = conditional_webdav_request(client.put(url), Some(expected))
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(
                update.headers()[header::IF_MATCH],
                normalize_webdav_etag(expected).unwrap()
            );
            assert!(!update.headers().contains_key(header::IF_NONE_MATCH));
        }
        for weak in ["W/\"v1\"", " W/\"v1\" ", "W/v1"] {
            match conditional_webdav_request(client.put(url), Some(weak)) {
                Err(SyncError::Config(message)) => {
                    assert!(message.contains("weak ETag"));
                    assert!(message.contains("strong ETag"));
                }
                _ => panic!("weak ETag must be rejected before sending a PUT"),
            }
        }
        assert!(matches!(
            conditional_webdav_request(client.put(url), Some("")),
            Err(SyncError::Config(_))
        ));
    }

    #[tokio::test]
    async fn weak_webdav_put_is_rejected_before_any_network_request() {
        let remote = WebDavBlobStore::from_config(&WebDavSyncConfig {
            endpoint_url: "https://dav.example.test".into(),
            ..Default::default()
        })
        .unwrap();
        let result = remote
            .put_blob(b"PPTV test container".to_vec(), Some("W/\"v1\"".into()))
            .await;
        match result {
            Err(SyncError::Config(message)) => assert!(message.contains("weak ETag")),
            _ => panic!("weak conditional PUT must fail with a configuration error"),
        }
    }
}
