use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use pipit_core::SecretText;
use pipit_core::ai_settings::{AiProtocol, AiProvider, AiProxy};
use pipit_vault::{VaultError, VaultService};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Response, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum AiError {
    #[error("Unlock the Vault to use this provider")]
    Locked,
    #[error("Configure provider credentials in the Vault")]
    MissingCredential,
    #[error("Invalid provider configuration: {0}")]
    Configuration(&'static str),
    #[error("The provider returned HTTP {0}")]
    Http(u16),
    #[error("The request timed out")]
    Timeout,
    #[error("Failed to communicate with the model provider")]
    Network,
    #[error("Invalid response from the model provider")]
    Response,
    #[error("The model response exceeded the client limit")]
    TooLarge,
    #[error("The request was stopped")]
    Cancelled,
}

fn network(error: reqwest::Error) -> AiError {
    if error.is_timeout() {
        AiError::Timeout
    } else {
        AiError::Network
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct ProviderSecrets {
    pub api_key: Option<SecretText>,
    pub headers: BTreeMap<String, SecretText>,
}

impl ProviderSecrets {
    pub fn store(&self, provider: &AiProvider, vault: &VaultService) -> Result<(), AiError> {
        build_headers(provider.protocol, self)?;
        let data = if self.api_key.is_none() && self.headers.is_empty() {
            Zeroizing::new(Vec::new())
        } else {
            Zeroizing::new(serde_json::to_vec(self).map_err(|_| AiError::Response)?)
        };
        vault
            .store_ai_provider_secret(provider.id, &data)
            .map_err(vault_error)
    }
}

fn vault_error(error: VaultError) -> AiError {
    match error {
        VaultError::Locked => AiError::Locked,
        _ => AiError::Configuration("Could not access the encrypted provider credentials"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: Role,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delta {
    Text(String),
    Reasoning(String),
}

#[derive(Debug, Clone)]
pub struct ModelStatus {
    pub elapsed: Duration,
    pub models: Vec<String>,
}

pub struct ProviderClient {
    client: Client,
    endpoint: Url,
    protocol: AiProtocol,
    model: String,
    manual_models: Vec<String>,
}

impl ProviderClient {
    pub fn validate_config(config: &AiProvider) -> Result<(), AiError> {
        endpoint(config)?;
        if let AiProxy::Custom(proxy) = &config.proxy {
            proxy_url(proxy)?;
        }
        Ok(())
    }

    pub fn open_with_secrets(
        config: &AiProvider,
        model_override: Option<&str>,
        secrets: &ProviderSecrets,
    ) -> Result<Self, AiError> {
        let (endpoint, local) = endpoint(config)?;
        if config.requires_credentials && secrets.api_key.is_none() && secrets.headers.is_empty() {
            return Err(AiError::MissingCredential);
        }
        let mut builder = Client::builder()
            .default_headers(build_headers(config.protocol, secrets)?)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(config.timeout_secs.clamp(5, 300)));
        builder = match &config.proxy {
            AiProxy::System if !local => builder,
            AiProxy::System | AiProxy::Direct => builder.no_proxy(),
            AiProxy::Custom(proxy) => {
                if local && !config.requires_credentials {
                    return Err(AiError::Configuration(
                        "Anonymous loopback models require a direct connection",
                    ));
                }
                builder
                    .no_proxy()
                    .proxy(reqwest::Proxy::all(proxy_url(proxy)?.as_str()).map_err(network)?)
            }
        };
        let model = model_override
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
            .or_else(|| config.primary_model())
            .unwrap_or_else(|| config.model.trim().to_owned());
        Ok(Self {
            client: builder.build().map_err(network)?,
            endpoint,
            protocol: config.protocol,
            model,
            manual_models: config.effective_enabled_models(),
        })
    }

    pub fn open_with_model(
        config: &AiProvider,
        model: &str,
        vault: &VaultService,
    ) -> Result<Self, AiError> {
        let (_, local) = endpoint(config)?;
        let secrets = load_provider_secrets(config, local, vault)?;
        Self::open_with_secrets(config, Some(model), &secrets)
    }

    pub fn open(config: &AiProvider, vault: &VaultService) -> Result<Self, AiError> {
        let (_, local) = endpoint(config)?;
        let secrets = load_provider_secrets(config, local, vault)?;
        Self::open_with_secrets(config, None, &secrets)
    }

    fn route(&self, segments: &[&str]) -> Url {
        let mut url = self.endpoint.clone();
        url.path_segments_mut()
            .expect("validated HTTP(S) endpoint")
            .pop_if_empty()
            .extend(segments);
        url
    }

    pub async fn models(&self) -> Result<ModelStatus, AiError> {
        let started = Instant::now();
        let route = if self.protocol == AiProtocol::Ollama {
            self.route(&["api", "tags"])
        } else {
            self.route(&["models"])
        };
        let response = self.client.get(route).send().await.map_err(network)?;
        let response = match accepted(response) {
            Err(AiError::Http(404 | 405)) if !self.model.is_empty() => {
                self.stream(
                    &[ChatMessage {
                        role: Role::User,
                        text: "Reply with OK.".into(),
                    }],
                    |_| true,
                )
                .await?;
                return Ok(ModelStatus {
                    elapsed: started.elapsed(),
                    models: self.manual_models.clone(),
                });
            }
            result => result?,
        };
        let value: Value = serde_json::from_slice(&read_bounded(response).await?)
            .map_err(|_| AiError::Response)?;
        let (list, key) = match self.protocol {
            AiProtocol::Gemini | AiProtocol::Ollama => ("models", "name"),
            _ => ("data", "id"),
        };
        let mut ids = self.manual_models.clone();
        ids.extend(
            value[list]
                .as_array()
                .ok_or(AiError::Response)?
                .iter()
                .take(2000)
                .filter_map(|model| {
                    if self.protocol == AiProtocol::Gemini
                        && model["supportedGenerationMethods"]
                            .as_array()
                            .is_some_and(|methods| {
                                !methods.iter().any(|method| method == "generateContent")
                            })
                    {
                        return None;
                    }
                    let name = model[key].as_str()?.trim_start_matches("models/");
                    (!name.is_empty() && name.len() <= 256).then(|| name.to_owned())
                }),
        );
        ids.sort_unstable();
        ids.dedup();
        Ok(ModelStatus {
            elapsed: started.elapsed(),
            models: ids,
        })
    }

    pub async fn stream(
        &self,
        messages: &[ChatMessage],
        mut emit: impl FnMut(Delta) -> bool,
    ) -> Result<(), AiError> {
        if self.model.is_empty() || self.model.len() > 256 || messages.is_empty() {
            return Err(AiError::Configuration("Choose a model and enter a message"));
        }
        let standard: Vec<_> = messages
            .iter()
            .map(|message| json!({"role": message.role.name(), "content": message.text}))
            .collect();
        let (route, body) = match self.protocol {
            AiProtocol::OpenAiChat | AiProtocol::DeepSeek => (
                self.route(&["chat", "completions"]),
                json!({ "model": self.model, "stream": true, "messages": standard }),
            ),
            AiProtocol::OpenAiResponses => (
                self.route(&["responses"]),
                json!({ "model": self.model, "stream": true, "input": standard, "store": false }),
            ),
            AiProtocol::Anthropic => (
                self.route(&["messages"]),
                json!({ "model": self.model, "stream": true, "messages": standard, "max_tokens": 4096 }),
            ),
            AiProtocol::Gemini => {
                let model = format!(
                    "{}:streamGenerateContent",
                    self.model.trim_start_matches("models/")
                );
                let mut route = self.route(&["models", &model]);
                route.query_pairs_mut().append_pair("alt", "sse");
                let contents: Vec<_> = messages
                    .iter()
                    .map(|message| {
                        let role = if message.role == Role::Assistant {
                            "model"
                        } else {
                            "user"
                        };
                        json!({"role": role, "parts": [{"text": message.text}]})
                    })
                    .collect();
                (route, json!({"contents": contents}))
            }
            AiProtocol::Ollama => (
                self.route(&["api", "chat"]),
                json!({ "model": self.model, "stream": true, "messages": standard }),
            ),
        };
        let mut response = accepted(
            self.client
                .post(route)
                .json(&body)
                .send()
                .await
                .map_err(network)?,
        )?;
        let mut framing = Framing::new(self.protocol == AiProtocol::Ollama);
        let mut size: usize = 0;
        let mut saw_delta = false;
        let mut receive = |event: Vec<u8>| {
            let value: Value = serde_json::from_slice(&event).map_err(|_| AiError::Response)?;
            if value.get("error").is_some_and(|error| !error.is_null())
                || matches!(
                    value["type"].as_str(),
                    Some("error" | "response.failed" | "response.incomplete")
                )
                || value
                    .get("promptFeedback")
                    .and_then(|feedback| feedback.get("blockReason"))
                    .is_some_and(|reason| !reason.is_null())
            {
                return Err(AiError::Response);
            }
            for delta in deltas(self.protocol, &value) {
                saw_delta = true;
                if !emit(delta) {
                    return Err(AiError::Cancelled);
                }
            }
            Ok(())
        };
        while let Some(bytes) = response.chunk().await.map_err(network)? {
            size = size.saturating_add(bytes.len());
            if size > MAX_RESPONSE_BYTES {
                return Err(AiError::TooLarge);
            }
            framing.push(&bytes, &mut receive)?;
            if framing.done {
                break;
            }
        }
        framing.finish(&mut receive)?;
        if !saw_delta {
            return Err(AiError::Response);
        }
        Ok(())
    }
}

fn load_provider_secrets(
    config: &AiProvider,
    local: bool,
    vault: &VaultService,
) -> Result<ProviderSecrets, AiError> {
    match vault.load_ai_provider_secret(config.id) {
        Ok(Some(data)) => serde_json::from_slice(&data).map_err(|_| AiError::Response),
        Ok(None) => Ok(ProviderSecrets::default()),
        Err(VaultError::Locked) if local && !config.requires_credentials => {
            Ok(ProviderSecrets::default())
        }
        Err(error) => Err(vault_error(error)),
    }
}

fn endpoint(config: &AiProvider) -> Result<(Url, bool), AiError> {
    let url = Url::parse(config.endpoint.trim())
        .map_err(|_| AiError::Configuration("Invalid base URL"))?;
    let local = url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if url.host().is_none()
        || !(url.scheme() == "https" || (local && url.scheme() == "http"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(AiError::Configuration(
            "Use an HTTPS base URL or loopback HTTP without embedded credentials",
        ));
    }
    Ok((url, local))
}

fn proxy_url(input: &str) -> Result<Url, AiError> {
    let url = Url::parse(input).map_err(|_| AiError::Configuration("Invalid proxy URL"))?;
    if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(AiError::Configuration(
            "Use an HTTP or SOCKS5 proxy URL without embedded credentials",
        ));
    }
    Ok(url)
}

fn build_headers(protocol: AiProtocol, secrets: &ProviderSecrets) -> Result<HeaderMap, AiError> {
    let mut headers = HeaderMap::new();
    for (name, value) in &secrets.headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| AiError::Configuration("Invalid header name"))?;
        if matches!(
            name.as_str(),
            "host"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "upgrade"
                | "proxy-authorization"
        ) {
            return Err(AiError::Configuration("The selected header is reserved"));
        }
        let mut value = HeaderValue::from_str(value.expose())
            .map_err(|_| AiError::Configuration("Invalid header value"))?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    if protocol == AiProtocol::Anthropic {
        headers
            .entry("anthropic-version")
            .or_insert(HeaderValue::from_static("2023-06-01"));
    }
    if let Some(key) = &secrets.api_key {
        let (name, value) = match protocol {
            AiProtocol::Anthropic => ("x-api-key", HeaderValue::from_str(key.expose())),
            AiProtocol::Gemini => ("x-goog-api-key", HeaderValue::from_str(key.expose())),
            _ => {
                let bearer = Zeroizing::new(format!("Bearer {}", key.expose()));
                ("authorization", HeaderValue::from_str(bearer.as_str()))
            }
        };
        let mut value = value.map_err(|_| AiError::Configuration("Invalid API key"))?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    Ok(headers)
}

fn accepted(response: Response) -> Result<Response, AiError> {
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(AiError::Http(response.status().as_u16()))
    }
}

async fn read_bounded(mut response: Response) -> Result<Vec<u8>, AiError> {
    let mut data = Vec::new();
    while let Some(bytes) = response.chunk().await.map_err(network)? {
        if data.len().saturating_add(bytes.len()) > MAX_RESPONSE_BYTES {
            return Err(AiError::TooLarge);
        }
        data.extend_from_slice(&bytes);
    }
    Ok(data)
}

struct Framing {
    line: Vec<u8>,
    event: Vec<u8>,
    ndjson: bool,
    done: bool,
}

impl Framing {
    fn new(ndjson: bool) -> Self {
        Self {
            line: Vec::new(),
            event: Vec::new(),
            ndjson,
            done: false,
        }
    }

    fn push(
        &mut self,
        mut bytes: &[u8],
        emit: &mut impl FnMut(Vec<u8>) -> Result<(), AiError>,
    ) -> Result<(), AiError> {
        while let Some(end) = bytes.iter().position(|&byte| byte == b'\n') {
            self.line.extend_from_slice(&bytes[..end]);
            self.end_line(emit)?;
            if self.done {
                return Ok(());
            }
            bytes = &bytes[end + 1..];
        }
        self.line.extend_from_slice(bytes);
        Ok(())
    }

    fn finish(
        &mut self,
        emit: &mut impl FnMut(Vec<u8>) -> Result<(), AiError>,
    ) -> Result<(), AiError> {
        if !self.line.is_empty() {
            self.end_line(emit)?;
        }
        self.dispatch(emit)
    }

    fn end_line(
        &mut self,
        emit: &mut impl FnMut(Vec<u8>) -> Result<(), AiError>,
    ) -> Result<(), AiError> {
        let line = std::mem::take(&mut self.line);
        let line = line.strip_suffix(b"\r").unwrap_or(&line);
        if self.ndjson {
            if !line.is_empty() {
                emit(line.to_vec())?;
            }
        } else if let Some(data) = line.strip_prefix(b"data:") {
            if !self.event.is_empty() {
                self.event.push(b'\n');
            }
            self.event
                .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
        } else if line.is_empty() {
            self.dispatch(emit)?;
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        emit: &mut impl FnMut(Vec<u8>) -> Result<(), AiError>,
    ) -> Result<(), AiError> {
        let payload = std::mem::take(&mut self.event);
        if payload == b"[DONE]" {
            self.done = true;
        } else if !payload.is_empty() {
            emit(payload)?;
        }
        Ok(())
    }
}

fn deltas(protocol: AiProtocol, value: &Value) -> Vec<Delta> {
    use AiProtocol::*;
    let mut result = Vec::new();
    let mut append = |text: &Value, reasoning: bool| {
        if let Some(text) = text.as_str().filter(|text| !text.is_empty()) {
            result.push(if reasoning {
                Delta::Reasoning(text.into())
            } else {
                Delta::Text(text.into())
            });
        }
    };
    match protocol {
        OpenAiChat | DeepSeek => {
            let delta = &value["choices"][0]["delta"];
            append(&delta["reasoning_content"], true);
            append(&delta["content"], false);
        }
        OpenAiResponses => match value["type"].as_str() {
            Some("response.output_text.delta" | "response.refusal.delta") => {
                append(&value["delta"], false)
            }
            Some("response.reasoning_summary_text.delta") => append(&value["delta"], true),
            _ => {}
        },
        Anthropic => {
            append(&value["delta"]["thinking"], true);
            append(&value["delta"]["text"], false);
        }
        Gemini => {
            if let Some(parts) = value["candidates"][0]["content"]["parts"].as_array() {
                for part in parts {
                    append(&part["text"], part["thought"] == true);
                }
            }
        }
        Ollama => {
            append(&value["message"]["thinking"], true);
            append(&value["message"]["content"], false);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_sse_and_ndjson_streams_keep_utf8_and_all_provider_deltas() {
        let cases = [
            (
                AiProtocol::OpenAiChat,
                json!({"choices":[{"delta":{"content":"磁盘"}}]}),
            ),
            (
                AiProtocol::OpenAiResponses,
                json!({"type":"response.output_text.delta","delta":"磁盘"}),
            ),
            (
                AiProtocol::Anthropic,
                json!({"delta":{"type":"text_delta","text":"磁盘"}}),
            ),
            (
                AiProtocol::Gemini,
                json!({"candidates":[{"content":{"parts":[{"text":"磁盘"}]}}]}),
            ),
            (
                AiProtocol::DeepSeek,
                json!({"choices":[{"delta":{"content":"磁盘"}}]}),
            ),
            (AiProtocol::Ollama, json!({"message":{"content":"磁盘"}})),
        ];
        for (protocol, payload) in cases {
            let ndjson = protocol == AiProtocol::Ollama;
            let stream = if ndjson {
                format!("{payload}\n")
            } else {
                format!("event: partial\r\ndata: {payload}\r\n\r\ndata: [DONE]\n\n")
            };
            let mut events = Vec::new();
            let mut emit = |data: Vec<u8>| {
                let value = serde_json::from_slice(&data).unwrap();
                events.extend(deltas(protocol, &value));
                Ok(())
            };
            let mut framing = Framing::new(ndjson);
            for byte in stream.bytes() {
                framing.push(&[byte], &mut emit).unwrap();
            }
            framing.finish(&mut emit).unwrap();
            assert_eq!(events, [Delta::Text("磁盘".into())], "{protocol:?}");
        }
    }

    #[tokio::test]
    async fn all_provider_requests_send_redacted_context_and_stream_the_fixture() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let directory = tempfile::tempdir().unwrap();
        let vault = VaultService::open(&directory.path().join("fixture.db")).unwrap();
        for (protocol, route, output) in [
            (
                AiProtocol::OpenAiChat,
                "/fixture/chat/completions",
                json!({"choices":[{"delta":{"content":"ok"}}]}),
            ),
            (
                AiProtocol::OpenAiResponses,
                "/fixture/responses",
                json!({"type":"response.output_text.delta","delta":"ok"}),
            ),
            (
                AiProtocol::Anthropic,
                "/fixture/messages",
                json!({"delta":{"text":"ok"}}),
            ),
            (
                AiProtocol::Gemini,
                "/fixture/models/demo:streamGenerateContent?alt=sse",
                json!({"candidates":[{"content":{"parts":[{"text":"ok"}]}}]}),
            ),
            (
                AiProtocol::DeepSeek,
                "/fixture/chat/completions",
                json!({"choices":[{"delta":{"content":"ok"}}]}),
            ),
            (
                AiProtocol::Ollama,
                "/fixture/api/chat",
                json!({"message":{"content":"ok"}}),
            ),
        ] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let mut config = AiProvider::new(protocol);
            config.endpoint = format!("http://{}/fixture", listener.local_addr().unwrap());
            config.requires_credentials = false;
            config.model = "demo".into();
            config.timeout_secs = 5;
            let client = ProviderClient::open(&config, &vault).unwrap();
            let fixture = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut first = String::new();
                socket.read_line(&mut first).await.unwrap();
                assert!(first.starts_with(&format!("POST {route} ")), "{first}");
                let mut content_length = None;
                loop {
                    let mut line = String::new();
                    socket.read_line(&mut line).await.unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    assert!(!line.is_empty());
                    if let Some(length) = line.to_ascii_lowercase().strip_prefix("content-length:")
                    {
                        content_length = Some(length.trim().parse::<usize>().unwrap());
                    }
                }
                let mut body = vec![0; content_length.unwrap()];
                socket.read_exact(&mut body).await.unwrap();
                let body = String::from_utf8(body).unwrap();
                assert!(body.contains("[REDACTED_SECRET]"));
                assert!(!body.contains("fixture-hidden-credential"));
                let body = if protocol == AiProtocol::Ollama {
                    format!("{output}\n")
                } else {
                    format!("data: {output}\r\n\r\n")
                };
                let mut socket = socket.into_inner();
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                socket.write_all(body.as_bytes()).await.unwrap();
            });
            let report = crate::context("PASSWORD=fixture-hidden-credential", 25, true);
            let mut deltas = Vec::new();
            client
                .stream(
                    &[ChatMessage {
                        role: Role::User,
                        text: report.text,
                    }],
                    |delta| {
                        deltas.push(delta);
                        true
                    },
                )
                .await
                .unwrap();
            fixture.await.unwrap();
            assert_eq!(deltas, [Delta::Text("ok".into())]);
        }
    }

    #[test]
    fn provider_requires_vault_and_credentials_never_join_settings_or_sync() {
        let directory = tempfile::tempdir().unwrap();
        let vault = VaultService::open(&directory.path().join("fixture.db")).unwrap();
        vault.initialize("sample test password").unwrap();
        let config = AiProvider::new(AiProtocol::OpenAiResponses);
        let key = "provider-test-key-placeholder";
        let secrets = ProviderSecrets {
            api_key: Some(SecretText::new(key)),
            headers: BTreeMap::from([("x-example".into(), SecretText::new("fixture-header"))]),
        };
        secrets.store(&config, &vault).unwrap();
        assert!(ProviderClient::open(&config, &vault).is_ok());
        assert!(!serde_json::to_string(&config).unwrap().contains(key));
        assert!(
            !String::from_utf8_lossy(&std::fs::read(directory.path().join("fixture.db")).unwrap())
                .contains(key)
        );
        vault.lock();
        assert!(matches!(
            ProviderClient::open(&config, &vault),
            Err(AiError::Locked)
        ));
        assert!(ProviderClient::open(&AiProvider::new(AiProtocol::Ollama), &vault).is_ok());
    }

    #[tokio::test]
    async fn open_with_model_overrides_model_in_request_body() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let directory = tempfile::tempdir().unwrap();
        let vault = VaultService::open(&directory.path().join("fixture.db")).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut config = AiProvider::new(AiProtocol::OpenAiChat);
        config.endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        config.requires_credentials = false;
        config.model = "default-model".into();
        config.set_enabled_models(vec!["default-model".into(), "override-model".into()]);
        config.timeout_secs = 5;

        let client = ProviderClient::open_with_model(&config, "override-model", &vault).unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let mut content_length = 0usize;
            loop {
                line.clear();
                reader.read_line(&mut line).await.unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(len) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = len.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; content_length];
            reader.read_exact(&mut body).await.unwrap();
            let parsed: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(parsed["model"].as_str(), Some("override-model"));
            let sse = format!(
                "data: {}\r\n\r\n",
                json!({"choices":[{"delta":{"content":"hi"}}]})
            );
            let mut socket = reader.into_inner();
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                        sse.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });

        let mut out = Vec::new();
        client
            .stream(
                &[ChatMessage {
                    role: Role::User,
                    text: "hello".into(),
                }],
                |delta| {
                    out.push(delta);
                    true
                },
            )
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(out, [Delta::Text("hi".into())]);
    }

    #[tokio::test]
    async fn open_with_secrets_fetches_models_without_vault_entry() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut config = AiProvider::new(AiProtocol::OpenAiChat);
        config.endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        config.requires_credentials = true;
        config.timeout_secs = 5;

        let secrets = ProviderSecrets {
            api_key: Some(SecretText::new("draft-key")),
            headers: BTreeMap::new(),
        };
        let client = ProviderClient::open_with_secrets(&config, None, &secrets).unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut request_line = String::new();
            reader.read_line(&mut request_line).await.unwrap();
            assert!(request_line.starts_with("GET /v1/models "));
            let mut saw_auth = false;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                if line == "\r\n" {
                    break;
                }
                if line.to_ascii_lowercase().starts_with("authorization:") {
                    assert!(line.contains("Bearer draft-key"));
                    saw_auth = true;
                }
            }
            assert!(saw_auth);
            let payload = json!({"data":[{"id":"gpt-4o"},{"id":"o3-mini"}]}).to_string();
            let mut socket = reader.into_inner();
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });

        let status = client.models().await.unwrap();
        server.await.unwrap();
        assert_eq!(status.models, vec!["gpt-4o", "o3-mini"]);
    }
}
