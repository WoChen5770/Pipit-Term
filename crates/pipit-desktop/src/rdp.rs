use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use ironrdp::cliprdr::CliprdrClient;
use ironrdp::connector::{self, ClientConnector, ConnectorErrorExt as _, Credentials, ServerName};
use ironrdp::graphics::image_processing::PixelFormat;
use ironrdp::input::{
    Database as InputDatabase, MouseButton as RdpMouseButton, MousePosition, Operation, Scancode,
    WheelRotations,
};
use ironrdp::pdu::gcc::KeyboardType;
use ironrdp::pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp::pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
use ironrdp::session::image::DecodedImage;
use ironrdp::session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{FramedWrite as _, NetworkClient, TokioFramed, split_tokio_framed};
use parking_lot::Mutex;
use pipit_core::{
    CoreError, CoreResult, DesktopClipboardChannelState, DesktopClipboardEvent,
    DesktopClipboardNoticeSeverity, DesktopClipboardStatus, DesktopFrameFormat, DesktopFrameUpdate,
    DesktopGeometry, DesktopInputEvent, DesktopTransport, RdpClipboardFileMode, RdpClipboardMode,
    RdpConfig, RdpDefaultsSettings, ResolvedRdpClipboardPolicy, SessionState,
};
use sha2::Digest as _;
use tokio::net::TcpStream;
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls;
use tracing::{info, warn};

use crate::framebuffer::{
    DesktopFrameBuffer, MAX_FB_HEIGHT, MAX_FB_PIXELS, MAX_FB_WIDTH, clamp_pointer,
};
use crate::rdp_clipboard::{
    BackendAction, ClipboardCommand, ClipboardSharedState, LocalClipboardPayload,
    PipitCliprdrBackend, RdpClipboardBridge, ValidatingCliprdrClient,
    cleanup_orphaned_staging_dirs_once, collect_local_file_descriptors, default_platform_bridge,
    normalize_newlines_to_lf,
};
use crate::vnc::DesktopStateCallback;
use ironrdp::svc::SvcProcessorMessages;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};

/// Key type identifier stored in Vault `known_hosts` for RDP TLS certificates.
pub const RDP_TLS_KEY_TYPE: &str = "rdp-tls-sha256";

/// Pacing interval between characters dispatched by `type_clipboard_text`.
const TYPE_CLIPBOARD_CHAR_DELAY: Duration = Duration::from_millis(2);

/// How long to wait for the server's `CLIPRDR` `MonitorReady` handshake after `Running` before
/// marking the channel unavailable by remote policy.
const MONITOR_READY_TIMEOUT: Duration = Duration::from_secs(6);

/// Interval for driving `CliprdrClient::drive_timeouts()`.
const CLIPRDR_TIMEOUT_TICK: Duration = Duration::from_secs(5);

const XT_SCANCODE_ENTER: u16 = 0x1C;
const XT_SCANCODE_TAB: u16 = 0x0F;

/// Server TLS certificate details presented during an RDP handshake before CredSSP/NLA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdpServerCert {
    pub host: String,
    pub port: u16,
    pub key_type: String,
    pub fingerprint_sha256: String,
    pub cert_base64: String,
}

/// Async pre-CredSSP certificate verifier (e.g. Vault `known_hosts` TOFU + user confirmation).
pub type RdpCertVerifier = Arc<
    dyn Fn(RdpServerCert) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync,
>;

/// Compute the OpenSSH-style `SHA256:<base64-no-pad>` fingerprint and base64 DER of an X.509 cert.
pub fn rdp_cert_fingerprint_sha256(cert_der: &[u8]) -> (String, String) {
    let digest = sha2::Sha256::digest(cert_der);
    let fp = format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
    );
    let b64 = base64::engine::general_purpose::STANDARD.encode(cert_der);
    (fp, b64)
}

/// Real async RDP graphical desktop session powered by IronRDP over TLS + CredSSP/NLA.
pub struct RdpSession {
    config: RdpConfig,
    framebuffer: Arc<DesktopFrameBuffer>,
    last_clipboard: Mutex<Option<String>>,
    clipboard_state: Arc<ClipboardSharedState>,
    clipboard_bridge: Mutex<Arc<dyn RdpClipboardBridge>>,
    clipboard_event_rx: Mutex<Option<mpsc::Receiver<DesktopClipboardEvent>>>,
    clipboard_cmd_tx: mpsc::UnboundedSender<ClipboardCommand>,
    clipboard_cmd_rx: Mutex<Option<mpsc::UnboundedReceiver<ClipboardCommand>>>,
    frame_tx: Mutex<Option<mpsc::Sender<DesktopFrameUpdate>>>,
    frame_rx: Mutex<Option<mpsc::Receiver<DesktopFrameUpdate>>>,
    input_tx: mpsc::UnboundedSender<DesktopInputEvent>,
    input_rx: Mutex<Option<mpsc::UnboundedReceiver<DesktopInputEvent>>>,
    typed_op_tx: mpsc::Sender<Vec<Operation>>,
    typed_op_rx: Mutex<Option<mpsc::Receiver<Vec<Operation>>>>,
    type_clipboard_gen: Arc<AtomicU64>,
    type_cancel_tx: watch::Sender<u64>,
    tokio_handle: Mutex<Option<TokioHandle>>,
    cert_verifier: Mutex<Option<RdpCertVerifier>>,
    closed: Arc<AtomicBool>,
    close_tx: watch::Sender<bool>,
}

impl Drop for RdpSession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

impl RdpSession {
    /// Create an `RdpSession` using factory-default RDP clipboard settings resolved against
    /// `config` overrides.
    pub fn new(config: RdpConfig, width: u32, height: u32) -> Arc<Self> {
        let policy = config.resolve_clipboard_policy(&RdpDefaultsSettings::default());
        Self::new_with_policy(config, width, height, policy)
    }

    /// Create an `RdpSession` with an explicit [`ResolvedRdpClipboardPolicy`].
    ///
    /// When `policy.clipboard_mode == RdpClipboardMode::Disabled`, the `CLIPRDR` static virtual
    /// channel is completely omitted from the RDP connection handshake.
    pub fn new_with_policy(
        config: RdpConfig,
        width: u32,
        height: u32,
        policy: ResolvedRdpClipboardPolicy,
    ) -> Arc<Self> {
        let (frame_tx, frame_rx) = mpsc::channel(64);
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (typed_op_tx, typed_op_rx) = mpsc::channel(64);
        let (clip_event_tx, clip_event_rx) = mpsc::channel(64);
        let (clip_cmd_tx, clip_cmd_rx) = mpsc::unbounded_channel();
        let (close_tx, _) = watch::channel(false);
        let (type_cancel_tx, _) = watch::channel(0_u64);

        let bridge = default_platform_bridge();
        let channel_registered = policy.clipboard_mode != RdpClipboardMode::Disabled;
        let clipboard_state = ClipboardSharedState::new(
            policy,
            channel_registered,
            bridge.temporary_directory(),
            clip_event_tx,
        );

        Arc::new(Self {
            config,
            framebuffer: DesktopFrameBuffer::new(width, height),
            last_clipboard: Mutex::new(None),
            clipboard_state,
            clipboard_bridge: Mutex::new(bridge),
            clipboard_event_rx: Mutex::new(Some(clip_event_rx)),
            clipboard_cmd_tx: clip_cmd_tx,
            clipboard_cmd_rx: Mutex::new(Some(clip_cmd_rx)),
            frame_tx: Mutex::new(Some(frame_tx)),
            frame_rx: Mutex::new(Some(frame_rx)),
            input_tx,
            input_rx: Mutex::new(Some(input_rx)),
            typed_op_tx,
            typed_op_rx: Mutex::new(Some(typed_op_rx)),
            type_clipboard_gen: Arc::new(AtomicU64::new(0)),
            type_cancel_tx,
            tokio_handle: Mutex::new(None),
            cert_verifier: Mutex::new(None),
            closed: Arc::new(AtomicBool::new(false)),
            close_tx,
        })
    }

    /// Replace the clipboard bridge before calling [`Self::start`] (e.g., to inject a
    /// [`MockClipboardBridge`](crate::rdp_clipboard::MockClipboardBridge) in tests).
    pub fn with_clipboard_bridge(&self, bridge: Arc<dyn RdpClipboardBridge>) {
        self.clipboard_state
            .set_temp_dir(bridge.temporary_directory());
        *self.clipboard_bridge.lock() = bridge;
    }

    /// Install a pre-CredSSP TLS certificate verifier (invoked before credentials are transmitted).
    pub fn set_cert_verifier(&self, verifier: RdpCertVerifier) {
        *self.cert_verifier.lock() = Some(verifier);
    }

    /// Start the real async IronRDP connection (X.224 + TLS + CredSSP/NLA + FastPath)
    /// and stream live BGRA8888 frames.
    pub fn start(self: &Arc<Self>, tokio_handle: &TokioHandle, on_state: DesktopStateCallback) {
        let Some(frame_tx) = self.frame_tx.lock().take() else {
            return;
        };
        let Some(input_rx) = self.input_rx.lock().take() else {
            return;
        };
        let Some(typed_op_rx) = self.typed_op_rx.lock().take() else {
            return;
        };
        let Some(clipboard_cmd_rx) = self.clipboard_cmd_rx.lock().take() else {
            return;
        };
        *self.tokio_handle.lock() = Some(tokio_handle.clone());
        cleanup_orphaned_staging_dirs_once();

        let config = self.config.clone();
        let framebuffer = Arc::clone(&self.framebuffer);
        let cert_verifier = self.cert_verifier.lock().clone();
        let clipboard_state = Arc::clone(&self.clipboard_state);
        let clipboard_bridge = Arc::clone(&self.clipboard_bridge.lock());
        let clipboard_cmd_tx = self.clipboard_cmd_tx.clone();
        let type_clipboard_gen = Arc::clone(&self.type_clipboard_gen);
        let type_cancel_tx = self.type_cancel_tx.clone();
        let closed = Arc::clone(&self.closed);
        let close_rx = self.close_tx.subscribe();

        tokio_handle.spawn(async move {
            on_state(SessionState::Connecting);
            match run_rdp_client(
                config,
                framebuffer,
                frame_tx,
                input_rx,
                typed_op_rx,
                clipboard_state,
                clipboard_bridge,
                clipboard_cmd_tx,
                clipboard_cmd_rx,
                type_clipboard_gen,
                type_cancel_tx,
                cert_verifier,
                Arc::clone(&closed),
                close_rx,
                Arc::clone(&on_state),
            )
            .await
            {
                Ok(()) => {
                    if !closed.load(Ordering::Acquire) {
                        on_state(SessionState::Disconnected {
                            reason: Some("RDP session closed by remote host".to_string()),
                        });
                    }
                }
                Err(err) => {
                    warn!("RDP session ended with error: {err}");
                    if !closed.load(Ordering::Acquire) {
                        on_state(SessionState::Disconnected { reason: Some(err) });
                    }
                }
            }
        });
    }

    pub fn config(&self) -> &RdpConfig {
        &self.config
    }

    pub fn framebuffer(&self) -> &Arc<DesktopFrameBuffer> {
        &self.framebuffer
    }

    pub fn last_clipboard(&self) -> Option<String> {
        self.last_clipboard.lock().clone()
    }

    pub fn clipboard_shared_state(&self) -> &Arc<ClipboardSharedState> {
        &self.clipboard_state
    }

    fn cancel_type_clipboard(&self) {
        let next = self.type_clipboard_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.type_cancel_tx.send(next);
    }
}

impl DesktopTransport for RdpSession {
    fn clipboard_status(&self) -> Option<DesktopClipboardStatus> {
        Some(self.clipboard_state.status())
    }

    fn take_clipboard_event_rx(&self) -> Option<mpsc::Receiver<DesktopClipboardEvent>> {
        self.clipboard_event_rx.lock().take()
    }

    fn set_clipboard_policy(
        &self,
        mode: RdpClipboardMode,
        file_mode: RdpClipboardFileMode,
    ) -> CoreResult<()> {
        let should_clear_remote = self.clipboard_state.update_policy(mode, file_mode)?;
        if should_clear_remote {
            let _ = self
                .clipboard_cmd_tx
                .send(ClipboardCommand::ClearAdvertisedFormatList);
        }
        Ok(())
    }

    fn cancel_clipboard_transfer(&self) -> CoreResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::TransportClosed);
        }
        let _ = self.clipboard_cmd_tx.send(ClipboardCommand::CancelTransfer);
        Ok(())
    }

    fn type_clipboard_text(&self, text: String) -> CoreResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::TransportClosed);
        }
        let max_chars = self.clipboard_state.policy().max_type_clipboard_chars;
        let normalized = match prepare_type_clipboard_text(&text, max_chars) {
            Ok(Some(s)) => s,
            Ok(None) => return Ok(()),
            Err(msg) => {
                self.clipboard_state
                    .emit_notice(DesktopClipboardNoticeSeverity::Warning, msg.clone());
                return Err(CoreError::Transport(msg));
            }
        };

        let my_gen = self.type_clipboard_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.type_cancel_tx.send(my_gen);
        let cancel_rx = self.type_cancel_tx.subscribe();
        let tx = self.typed_op_tx.clone();
        let closed = Arc::clone(&self.closed);
        let batches = type_clipboard_operations(&normalized);

        let handle = self
            .tokio_handle
            .lock()
            .clone()
            .or_else(|| TokioHandle::try_current().ok())
            .ok_or_else(|| CoreError::Transport("RDP session runtime is not active".to_string()))?;

        handle.spawn(dispatch_type_clipboard_ops(
            batches,
            tx,
            cancel_rx,
            my_gen,
            closed,
            TYPE_CLIPBOARD_CHAR_DELAY,
        ));
        Ok(())
    }

    fn geometry(&self) -> DesktopGeometry {
        self.framebuffer.geometry()
    }

    fn resize(&self, geometry: DesktopGeometry) -> CoreResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::TransportClosed);
        }
        self.framebuffer.resize(geometry.width, geometry.height);
        Ok(())
    }

    fn send_input(&self, event: DesktopInputEvent) -> CoreResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::TransportClosed);
        }
        if matches!(event, DesktopInputEvent::Key { .. }) {
            self.cancel_type_clipboard();
        }
        if let DesktopInputEvent::ClipboardText(ref text) = event {
            *self.last_clipboard.lock() = Some(text.clone());
        }
        let _ = self.input_tx.send(event);
        Ok(())
    }

    fn take_frame_rx(&self) -> Option<mpsc::Receiver<DesktopFrameUpdate>> {
        self.frame_rx.lock().take()
    }

    fn close(&self) -> CoreResult<()> {
        self.closed.store(true, Ordering::Release);
        self.cancel_type_clipboard();
        self.clipboard_state.purge_staging();
        let _ = self.close_tx.send(true);
        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        "RDP"
    }
}

/// Normalize CRLF/CR to LF and enforce `max_chars` without silently truncating.
/// Returns `Ok(None)` when the normalized text is empty.
pub(crate) fn prepare_type_clipboard_text(
    text: &str,
    max_chars: usize,
) -> Result<Option<String>, String> {
    let normalized = normalize_newlines_to_lf(text);
    if normalized.is_empty() {
        return Ok(None);
    }
    let char_count = normalized.chars().count();
    if char_count > max_chars {
        return Err(format!(
            "Type Clipboard text exceeds limit ({char_count} chars > {max_chars} chars); refusing to truncate"
        ));
    }
    Ok(Some(normalized))
}

/// Convert LF-normalized text into per-character press+release `Operation` batches so
/// cancellation between characters never leaves a key stuck down.
pub(crate) fn type_clipboard_operations(normalized: &str) -> Vec<Vec<Operation>> {
    let mut batches = Vec::with_capacity(normalized.chars().count());
    for ch in normalized.chars() {
        let ops = match ch {
            '\n' => {
                let sc = Scancode::from_u16(XT_SCANCODE_ENTER);
                vec![Operation::KeyPressed(sc), Operation::KeyReleased(sc)]
            }
            '\t' => {
                let sc = Scancode::from_u16(XT_SCANCODE_TAB);
                vec![Operation::KeyPressed(sc), Operation::KeyReleased(sc)]
            }
            other => vec![
                Operation::UnicodeKeyPressed(other),
                Operation::UnicodeKeyReleased(other),
            ],
        };
        batches.push(ops);
    }
    batches
}

async fn dispatch_type_clipboard_ops(
    batches: Vec<Vec<Operation>>,
    tx: mpsc::Sender<Vec<Operation>>,
    mut cancel_rx: watch::Receiver<u64>,
    my_gen: u64,
    closed: Arc<AtomicBool>,
    char_delay: Duration,
) {
    let total = batches.len();
    for (idx, ops) in batches.into_iter().enumerate() {
        if closed.load(Ordering::Acquire) || *cancel_rx.borrow() != my_gen {
            return;
        }
        tokio::select! {
            _ = cancel_rx.wait_for(|&g| g != my_gen) => return,
            res = tx.send(ops) => {
                if res.is_err() {
                    return;
                }
            }
        }
        if idx + 1 < total && !char_delay.is_zero() {
            tokio::select! {
                _ = cancel_rx.wait_for(|&g| g != my_gen) => return,
                _ = tokio::time::sleep(char_delay) => {}
            }
        }
    }
}

struct NoopNetworkClient;

impl NetworkClient for NoopNetworkClient {
    async fn send(
        &mut self,
        _network_request: &ironrdp::connector::sspi::generator::NetworkRequest,
    ) -> connector::ConnectorResult<Vec<u8>> {
        Err(connector::ConnectorError::general(
            "Kerberos KDC proxy network requests are not configured",
        ))
    }
}

#[derive(Debug)]
struct AcceptAnyRdpServerCert;

impl rustls::client::danger::ServerCertVerifier for AcceptAnyRdpServerCert {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    #[allow(deprecated)]
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    #[allow(deprecated)]
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    #[allow(deprecated)]
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[allow(deprecated)]
async fn tls_upgrade(
    stream: TcpStream,
    hostname: &str,
    port: u16,
) -> Result<
    (
        tokio_rustls::client::TlsStream<TcpStream>,
        Vec<u8>,
        RdpServerCert,
    ),
    String,
> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS protocol config error: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyRdpServerCert))
        .with_no_client_auth();
    // CredSSP requires TLS session resumption to be disabled.
    tls_cfg.resumption = rustls::client::Resumption::disabled();

    let server_name = rustls::pki_types::ServerName::try_from(hostname.to_string())
        .or_else(|_| rustls::pki_types::ServerName::try_from("localhost".to_string()))
        .map_err(|e| format!("Invalid TLS server name: {e}"))?;

    let connector = TlsConnector::from(Arc::new(tls_cfg));
    let tls_stream = connector
        .connect(server_name, stream)
        .await
        .map_err(|e| format!("RDP TLS handshake failed: {e}"))?;

    let peer_cert_der = tls_stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|certs| certs.first())
        .ok_or_else(|| "RDP server did not present a TLS certificate".to_string())?;

    let (fingerprint_sha256, cert_base64) = rdp_cert_fingerprint_sha256(peer_cert_der.as_ref());
    let server_cert = RdpServerCert {
        host: hostname.to_string(),
        port,
        key_type: RDP_TLS_KEY_TYPE.to_string(),
        fingerprint_sha256,
        cert_base64,
    };

    use x509_cert::der::Decode as _;
    let cert = x509_cert::Certificate::from_der(peer_cert_der.as_ref())
        .map_err(|e| format!("Failed to parse RDP server X.509 certificate: {e}"))?;
    let pub_key = cert
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .as_bytes()
        .ok_or_else(|| "RDP server public key BIT STRING is not byte-aligned".to_string())?
        .to_vec();

    Ok((tls_stream, pub_key, server_cert))
}

fn build_connector_config(config: &RdpConfig, width: u16, height: u16) -> connector::Config {
    let password = config
        .password
        .as_ref()
        .map(|p| p.expose().to_string())
        .unwrap_or_default();

    connector::Config {
        credentials: Credentials::UsernamePassword {
            username: config.username.clone(),
            password,
        },
        domain: config.domain.clone(),
        enable_tls: true,
        enable_credssp: config.enable_nla,
        keyboard_type: KeyboardType::IbmEnhanced,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: connector::DesktopSize { width, height },
        bitmap: None,
        client_build: 0,
        client_name: "PipitTerm".to_owned(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".to_owned(),
        #[cfg(windows)]
        platform: MajorPlatformType::WINDOWS,
        #[cfg(target_os = "macos")]
        platform: MajorPlatformType::MACINTOSH,
        #[cfg(not(any(windows, target_os = "macos")))]
        platform: MajorPlatformType::UNIX,
        // GPUI always renders the native OS cursor over the RDP canvas (and does not expose
        // CursorStyle::None or custom bitmap cursors), so disable IronRDP client-side pointer
        // software rendering to avoid drawing a second overlapping cursor into the framebuffer.
        enable_server_pointer: false,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        compression_type: None,
        pointer_software_rendering: false,
        multitransport_flags: None,
        performance_flags: PerformanceFlags::default(),
        desktop_scale_factor: 0,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        alternate_shell: String::new(),
        work_dir: String::new(),
    }
}

async fn wait_for_close(close_rx: &mut watch::Receiver<bool>) {
    let _ = close_rx.wait_for(|&closed| closed).await;
}

async fn write_cliprdr_frame<W>(writer: &mut W, frame: Vec<u8>) -> Result<(), String>
where
    W: ironrdp_tokio::FramedWrite + Unpin,
{
    if !frame.is_empty() {
        writer
            .write_all(&frame)
            .await
            .map_err(|e| format!("RDP clipboard write error: {e}"))?;
    }
    Ok(())
}

fn encode_cliprdr_messages(
    active_stage: &ActiveStage,
    messages: SvcProcessorMessages<ValidatingCliprdrClient>,
) -> Result<Vec<u8>, String> {
    active_stage
        .process_svc_processor_messages(messages)
        .map_err(|e| format!("RDP clipboard SVC encoding error: {e}"))
}

fn spawn_local_snapshot_read(
    bridge: &Arc<dyn RdpClipboardBridge>,
    cmd_tx: &mpsc::UnboundedSender<ClipboardCommand>,
    state: &Arc<ClipboardSharedState>,
    force_init_list: bool,
) {
    let bridge = Arc::clone(bridge);
    let cmd_tx = cmd_tx.clone();
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let snapshot = match bridge.read_snapshot().await {
            Ok(snap) => snap,
            Err(err) => {
                warn!("Failed to read local clipboard snapshot: {err}");
                if !force_init_list {
                    state.emit_notice(
                        DesktopClipboardNoticeSeverity::Warning,
                        format!("Local clipboard read failed: {err}"),
                    );
                }
                None
            }
        };
        let _ = cmd_tx.send(ClipboardCommand::LocalSnapshotLoaded {
            snapshot,
            force_init_list,
        });
    });
}

fn spawn_local_file_scan(
    paths: Vec<std::path::PathBuf>,
    sequence: Option<u64>,
    state: &Arc<ClipboardSharedState>,
    cmd_tx: &mpsc::UnboundedSender<ClipboardCommand>,
    force_init_list: bool,
) {
    let limits = state.file_transfer_limits();
    let cmd_tx = cmd_tx.clone();
    tokio::task::spawn_blocking(move || {
        let result = collect_local_file_descriptors(&paths, &limits);
        let _ = cmd_tx.send(ClipboardCommand::LocalFilesPrepared {
            sequence,
            result,
            force_init_list,
        });
    });
}

async fn drain_clipboard_actions<W>(
    active_stage: &mut ActiveStage,
    writer: &mut W,
    clipboard_state: &Arc<ClipboardSharedState>,
    clipboard_bridge: &Arc<dyn RdpClipboardBridge>,
    clipboard_cmd_tx: &mpsc::UnboundedSender<ClipboardCommand>,
) -> Result<(), String>
where
    W: ironrdp_tokio::FramedWrite + Unpin,
{
    let actions = clipboard_state.drain_actions();
    for action in actions {
        match action {
            BackendAction::RequestLocalFormatList => {
                if !clipboard_state.allows_local_to_remote_any() {
                    let frame = active_stage
                        .get_svc_processor_mut::<ValidatingCliprdrClient>()
                        .and_then(|c| c.initiate_copy(&[]).ok())
                        .map(|msgs| encode_cliprdr_messages(active_stage, msgs))
                        .transpose()?;
                    if let Some(frame) = frame {
                        write_cliprdr_frame(writer, frame).await?;
                    }
                } else {
                    spawn_local_snapshot_read(
                        clipboard_bridge,
                        clipboard_cmd_tx,
                        clipboard_state,
                        true,
                    );
                }
            }
            BackendAction::InitiateCopy(formats) => {
                let frame = active_stage
                    .get_svc_processor_mut::<ValidatingCliprdrClient>()
                    .map(|c| c.initiate_copy(&formats))
                    .transpose()
                    .map_err(|e| format!("CLIPRDR initiate_copy failed: {e}"))?
                    .map(|msgs| encode_cliprdr_messages(active_stage, msgs))
                    .transpose()?;
                if let Some(frame) = frame {
                    write_cliprdr_frame(writer, frame).await?;
                }
            }
            BackendAction::InitiateFileCopy(descriptors) => {
                let frame = active_stage
                    .get_svc_processor_mut::<ValidatingCliprdrClient>()
                    .map(|c| c.initiate_file_copy(descriptors))
                    .transpose()
                    .map_err(|e| format!("CLIPRDR initiate_file_copy failed: {e}"))?
                    .map(|msgs| encode_cliprdr_messages(active_stage, msgs))
                    .transpose()?;
                if let Some(frame) = frame {
                    write_cliprdr_frame(writer, frame).await?;
                }
            }
            BackendAction::SubmitFormatData(resp) => {
                let frame = active_stage
                    .get_svc_processor_mut::<ValidatingCliprdrClient>()
                    .map(|c| c.submit_format_data(resp))
                    .transpose()
                    .map_err(|e| format!("CLIPRDR submit_format_data failed: {e}"))?
                    .map(|msgs| encode_cliprdr_messages(active_stage, msgs))
                    .transpose()?;
                if let Some(frame) = frame {
                    write_cliprdr_frame(writer, frame).await?;
                }
            }
            BackendAction::SubmitFileContents(resp) => {
                let frame = active_stage
                    .get_svc_processor_mut::<ValidatingCliprdrClient>()
                    .map(|c| c.submit_file_contents(resp))
                    .transpose()
                    .map_err(|e| format!("CLIPRDR submit_file_contents failed: {e}"))?
                    .map(|msgs| encode_cliprdr_messages(active_stage, msgs))
                    .transpose()?;
                if let Some(frame) = frame {
                    write_cliprdr_frame(writer, frame).await?;
                }
            }
            BackendAction::RequestFileContents(req) => {
                let frame = active_stage
                    .get_svc_processor_mut::<ValidatingCliprdrClient>()
                    .map(|c| c.request_file_contents(req))
                    .transpose()
                    .map_err(|e| format!("CLIPRDR request_file_contents failed: {e}"))?
                    .map(|msgs| encode_cliprdr_messages(active_stage, msgs))
                    .transpose()?;
                if let Some(frame) = frame {
                    write_cliprdr_frame(writer, frame).await?;
                }
            }
            BackendAction::InitiatePaste(format_id) => {
                let frame = active_stage
                    .get_svc_processor_mut::<ValidatingCliprdrClient>()
                    .map(|c| c.initiate_paste(format_id))
                    .transpose()
                    .map_err(|e| format!("CLIPRDR initiate_paste failed: {e}"))?
                    .map(|msgs| encode_cliprdr_messages(active_stage, msgs))
                    .transpose()?;
                if let Some(frame) = frame {
                    write_cliprdr_frame(writer, frame).await?;
                }
            }
            BackendAction::WriteRemoteText(text) => {
                clipboard_state.purge_completed_batch();
                let bridge = Arc::clone(clipboard_bridge);
                let state = Arc::clone(clipboard_state);
                tokio::spawn(async move {
                    match bridge.write_text(text).await {
                        Ok(seq) => state.record_remote_write_sequence(seq),
                        Err(err) => {
                            warn!("Failed writing remote clipboard text: {err}");
                            state.emit_notice(
                                DesktopClipboardNoticeSeverity::Warning,
                                format!("Failed to update local clipboard text: {err}"),
                            );
                        }
                    }
                });
            }
            BackendAction::WriteRemoteImagePng(png) => {
                clipboard_state.purge_completed_batch();
                let bridge = Arc::clone(clipboard_bridge);
                let state = Arc::clone(clipboard_state);
                tokio::spawn(async move {
                    match bridge.write_image_png(png).await {
                        Ok(seq) => state.record_remote_write_sequence(seq),
                        Err(err) => {
                            warn!("Failed writing remote clipboard image: {err}");
                            state.emit_notice(
                                DesktopClipboardNoticeSeverity::Warning,
                                format!("Failed to update local clipboard image: {err}"),
                            );
                        }
                    }
                });
            }
            BackendAction::WriteRemoteFiles(paths) => {
                let bridge = Arc::clone(clipboard_bridge);
                let state = Arc::clone(clipboard_state);
                tokio::spawn(async move {
                    match bridge.write_files(paths).await {
                        Ok(seq) => state.record_remote_write_sequence(seq),
                        Err(err) => {
                            warn!("Failed exposing staged remote files on local clipboard: {err}");
                            state.purge_completed_batch();
                            state.emit_notice(
                                DesktopClipboardNoticeSeverity::Warning,
                                format!("Failed to update local clipboard files: {err}"),
                            );
                        }
                    }
                });
            }
            BackendAction::ReadLocalFileChunk {
                stream_id,
                snapshot_id,
                file_index,
                file_name,
                path,
                offset,
                length,
                expected_size,
            } => {
                let cmd_tx = clipboard_cmd_tx.clone();
                tokio::task::spawn_blocking(move || {
                    let result = (|| -> Result<Vec<u8>, String> {
                        let mut f = std::fs::File::open(&path).map_err(|e| e.to_string())?;
                        f.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
                        let mut buf = vec![0_u8; length as usize];
                        let mut filled = 0_usize;
                        while filled < buf.len() {
                            let n = f.read(&mut buf[filled..]).map_err(|e| e.to_string())?;
                            if n == 0 {
                                break;
                            }
                            filled += n;
                        }
                        buf.truncate(filled);
                        Ok(buf)
                    })();
                    let _ = cmd_tx.send(ClipboardCommand::LocalFileChunkRead {
                        stream_id,
                        snapshot_id,
                        file_index,
                        file_name,
                        offset,
                        expected_size,
                        result,
                    });
                });
            }
            BackendAction::WriteRemoteFileChunk {
                transfer_id,
                mut file,
                chunk,
                is_file_done,
            } => {
                let cmd_tx = clipboard_cmd_tx.clone();
                tokio::task::spawn_blocking(move || {
                    let result = (|| -> Result<Option<std::fs::File>, String> {
                        file.write_all(&chunk).map_err(|e| e.to_string())?;
                        if is_file_done {
                            file.flush().map_err(|e| e.to_string())?;
                            Ok(None)
                        } else {
                            Ok(Some(file))
                        }
                    })();
                    let _ = cmd_tx.send(ClipboardCommand::RemoteFileChunkWritten {
                        transfer_id,
                        result,
                    });
                });
            }
        }
    }
    Ok(())
}

async fn apply_fastpath_ops<W>(
    active_stage: &mut ActiveStage,
    image: &mut DecodedImage,
    input_db: &mut InputDatabase,
    framebuffer: &DesktopFrameBuffer,
    frame_tx: &mpsc::Sender<DesktopFrameUpdate>,
    writer: &mut W,
    ops: Vec<Operation>,
) -> Result<bool, String>
where
    W: ironrdp_tokio::FramedWrite + Unpin,
{
    if ops.is_empty() {
        return Ok(false);
    }
    let fastpath_events = input_db.apply(ops);
    if fastpath_events.is_empty() {
        return Ok(false);
    }
    let outputs = active_stage
        .process_fastpath_input(image, &fastpath_events)
        .map_err(|e| format!("RDP input encoding error: {e}"))?;
    for out in outputs {
        match out {
            ActiveStageOutput::ResponseFrame(frame) => {
                writer
                    .write_all(&frame)
                    .await
                    .map_err(|e| format!("RDP input write error: {e}"))?;
            }
            ActiveStageOutput::GraphicsUpdate(rect) => {
                emit_dirty_rect(image, rect, framebuffer, frame_tx);
            }
            ActiveStageOutput::Terminate(_) => return Ok(true),
            _ => {}
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
async fn run_rdp_client(
    config: RdpConfig,
    framebuffer: Arc<DesktopFrameBuffer>,
    frame_tx: mpsc::Sender<DesktopFrameUpdate>,
    mut input_rx: mpsc::UnboundedReceiver<DesktopInputEvent>,
    mut typed_op_rx: mpsc::Receiver<Vec<Operation>>,
    clipboard_state: Arc<ClipboardSharedState>,
    clipboard_bridge: Arc<dyn RdpClipboardBridge>,
    clipboard_cmd_tx: mpsc::UnboundedSender<ClipboardCommand>,
    mut clipboard_cmd_rx: mpsc::UnboundedReceiver<ClipboardCommand>,
    type_clipboard_gen: Arc<AtomicU64>,
    type_cancel_tx: watch::Sender<u64>,
    cert_verifier: Option<RdpCertVerifier>,
    closed: Arc<AtomicBool>,
    mut close_rx: watch::Receiver<bool>,
    on_state: DesktopStateCallback,
) -> Result<(), String> {
    let addr = if config.hostname.contains(':') && !config.hostname.starts_with('[') {
        format!("[{}]:{}", config.hostname, config.port)
    } else {
        format!("{}:{}", config.hostname, config.port)
    };
    let register_cliprdr = clipboard_state.channel_registered();
    struct StagingCleanupGuard(Arc<ClipboardSharedState>);
    impl Drop for StagingCleanupGuard {
        fn drop(&mut self) {
            self.0.purge_staging();
        }
    }
    let _staging_cleanup = StagingCleanupGuard(Arc::clone(&clipboard_state));
    info!(
        %addr,
        user = %config.username,
        nla = config.enable_nla,
        cliprdr = register_cliprdr,
        "Connecting to RDP server"
    );

    if *close_rx.borrow() || closed.load(Ordering::Acquire) {
        return Ok(());
    }
    let tcp_stream = tokio::select! {
        _ = wait_for_close(&mut close_rx) => return Ok(()),
        res = tokio::time::timeout(
            Duration::from_secs(10),
            TcpStream::connect((config.hostname.as_str(), config.port)),
        ) => res
            .map_err(|_| format!("Connection timed out connecting to {addr}"))?
            .map_err(|e| format!("Failed to connect to {addr}: {e}"))?,
    };
    let _ = tcp_stream.set_nodelay(true);

    let client_addr = tcp_stream
        .local_addr()
        .map_err(|e| format!("Failed to read local socket address: {e}"))?;

    let geom = framebuffer.geometry();
    let connector_cfg = build_connector_config(
        &config,
        geom.width.clamp(320, 4096) as u16,
        geom.height.clamp(240, 2160) as u16,
    );

    let (mut connector, should_upgrade, tls_stream, server_public_key, server_cert) = tokio::select! {
        _ = wait_for_close(&mut close_rx) => return Ok(()),
        res = tokio::time::timeout(Duration::from_secs(20), async {
            let mut framed = TokioFramed::new(tcp_stream);
            let mut connector = ClientConnector::new(connector_cfg, client_addr);
            if register_cliprdr {
                let backend = Box::new(PipitCliprdrBackend::new(Arc::clone(&clipboard_state)));
                let cliprdr = ValidatingCliprdrClient::new(
                    CliprdrClient::new(backend),
                    Arc::clone(&clipboard_state),
                );
                connector = connector.with_static_channel(cliprdr);
            }

            let should_upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut connector)
                .await
                .map_err(|e| format!("RDP negotiation failed: {e}"))?;

            let initial_stream = framed.into_inner_no_leftover();
            let (tls_stream, server_public_key, server_cert) =
                tls_upgrade(initial_stream, &config.hostname, config.port).await?;

            Ok::<_, String>(
                (connector, should_upgrade, tls_stream, server_public_key, server_cert),
            )
        }) => res.map_err(|_| "RDP handshake timed out".to_string())??,
    };

    if let Some(verifier) = cert_verifier {
        tokio::select! {
            _ = wait_for_close(&mut close_rx) => return Ok(()),
            res = verifier(server_cert) => res?,
        }
    }

    let (connection_result, upgraded_framed) = tokio::select! {
        _ = wait_for_close(&mut close_rx) => return Ok(()),
        res = tokio::time::timeout(Duration::from_secs(20), async {
            let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);
            let mut upgraded_framed = TokioFramed::new(tls_stream);

            let mut network_client = NoopNetworkClient;
            let connection_result = ironrdp_tokio::connect_finalize(
                upgraded,
                connector,
                &mut upgraded_framed,
                &mut network_client,
                ServerName::new(config.hostname.clone()),
                server_public_key,
                None,
            )
            .await
            .map_err(|e| format!("RDP authentication/finalization failed: {e}"))?;

            Ok::<_, String>((connection_result, upgraded_framed))
        }) => res.map_err(|_| "RDP authentication timed out".to_string())??,
    };

    let desktop_w = connection_result.desktop_size.width;
    let desktop_h = connection_result.desktop_size.height;
    let w_u32 = u32::from(desktop_w);
    let h_u32 = u32::from(desktop_h);
    if w_u32 == 0
        || h_u32 == 0
        || w_u32 > MAX_FB_WIDTH
        || h_u32 > MAX_FB_HEIGHT
        || (w_u32 as usize).saturating_mul(h_u32 as usize) > MAX_FB_PIXELS
    {
        return Err(format!(
            "RDP server negotiated unsupported desktop dimensions {desktop_w}x{desktop_h}"
        ));
    }
    info!(%addr, desktop_w, desktop_h, "RDP session active");

    framebuffer.resize(w_u32, h_u32);
    on_state(SessionState::Running);

    let mut image = DecodedImage::new(PixelFormat::BgrA32, desktop_w, desktop_h);
    let mut active_stage = ActiveStageBuilder {
        static_channels: connection_result.static_channels,
        user_channel_id: connection_result.user_channel_id,
        io_channel_id: connection_result.io_channel_id,
        message_channel_id: connection_result.message_channel_id,
        share_id: connection_result.share_id,
        compression_type: connection_result.compression_type,
        enable_server_pointer: connection_result.enable_server_pointer,
        pointer_software_rendering: connection_result.pointer_software_rendering,
    }
    .build();

    let (watch_tx, mut watch_rx) = mpsc::channel(32);
    let _watcher_guard = if register_cliprdr {
        clipboard_bridge.start_watcher(watch_tx)
    } else {
        None
    };

    let mut timeout_interval = tokio::time::interval(CLIPRDR_TIMEOUT_TICK);
    timeout_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip immediate initial tick.
    timeout_interval.tick().await;

    let monitor_ready_deadline = tokio::time::Instant::now() + MONITOR_READY_TIMEOUT;
    let mut monitor_ready_timed_out = false;

    let mut input_db = InputDatabase::new();
    let (mut reader, mut writer) = split_tokio_framed(upgraded_framed);

    loop {
        if *close_rx.borrow() || closed.load(Ordering::Acquire) {
            break;
        }
        tokio::select! {
            _ = wait_for_close(&mut close_rx) => {
                break;
            }
            pdu_res = reader.read_pdu() => {
                let (action, payload) = pdu_res
                    .map_err(|e| format!("RDP connection read error: {e}"))?;
                let outputs = active_stage
                    .process(&mut image, action, &payload)
                    .map_err(|e| format!("RDP session processing error: {e}"))?;
                for out in outputs {
                    match out {
                        ActiveStageOutput::ResponseFrame(frame) => {
                            writer
                                .write_all(&frame)
                                .await
                                .map_err(|e| format!("RDP write error: {e}"))?;
                        }
                        ActiveStageOutput::GraphicsUpdate(rect) => {
                            emit_dirty_rect(&image, rect, &framebuffer, &frame_tx);
                        }
                        ActiveStageOutput::Terminate(reason) => {
                            info!(?reason, "RDP server requested termination");
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                if register_cliprdr {
                    drain_clipboard_actions(
                        &mut active_stage,
                        &mut writer,
                        &clipboard_state,
                        &clipboard_bridge,
                        &clipboard_cmd_tx,
                    )
                    .await?;
                }
            }
            maybe_ev = input_rx.recv() => {
                let Some(ev) = maybe_ev else { break };
                if matches!(ev, DesktopInputEvent::Key { .. }) {
                    let next = type_clipboard_gen.fetch_add(1, Ordering::AcqRel) + 1;
                    let _ = type_cancel_tx.send(next);
                }
                let ops = translate_input_event(ev, u32::from(image.width()), u32::from(image.height()));
                if apply_fastpath_ops(
                    &mut active_stage,
                    &mut image,
                    &mut input_db,
                    &framebuffer,
                    &frame_tx,
                    &mut writer,
                    ops,
                )
                .await?
                {
                    return Ok(());
                }
            }
            Some(ops) = typed_op_rx.recv() => {
                if apply_fastpath_ops(
                    &mut active_stage,
                    &mut image,
                    &mut input_db,
                    &framebuffer,
                    &frame_tx,
                    &mut writer,
                    ops,
                )
                .await?
                {
                    return Ok(());
                }
            }
            Some(notif) = watch_rx.recv(), if register_cliprdr => {
                if clipboard_state.is_ready()
                    && clipboard_state.allows_local_to_remote_any()
                    && !clipboard_state.is_echo_sequence(notif.sequence)
                {
                    spawn_local_snapshot_read(
                        &clipboard_bridge,
                        &clipboard_cmd_tx,
                        &clipboard_state,
                        false,
                    );
                }
            }
            Some(cmd) = clipboard_cmd_rx.recv() => {
                if !register_cliprdr {
                    continue;
                }
                match cmd {
                    ClipboardCommand::LocalClipboardChanged(notif) => {
                        if clipboard_state.is_ready()
                            && clipboard_state.allows_local_to_remote_any()
                            && !clipboard_state.is_echo_sequence(notif.sequence)
                        {
                            spawn_local_snapshot_read(
                                &clipboard_bridge,
                                &clipboard_cmd_tx,
                                &clipboard_state,
                                false,
                            );
                        }
                    }
                    ClipboardCommand::LocalSnapshotLoaded { snapshot, force_init_list } => {
                        if !force_init_list && !clipboard_state.is_ready() {
                            continue;
                        }
                        if let Some(ref snap) = snapshot
                            && let LocalClipboardPayload::Files(ref paths) = snap.payload
                        {
                            if clipboard_state.should_scan_local_files(
                                snap.sequence,
                                paths,
                                force_init_list,
                            ) {
                                spawn_local_file_scan(
                                    paths.clone(),
                                    snap.sequence,
                                    &clipboard_state,
                                    &clipboard_cmd_tx,
                                    force_init_list,
                                );
                            }
                            if force_init_list {
                                let frame = active_stage
                                    .get_svc_processor_mut::<ValidatingCliprdrClient>()
                                    .map(|c| c.initiate_copy(&[]))
                                    .transpose()
                                    .map_err(|e| format!("CLIPRDR init FormatList failed: {e}"))?
                                    .map(|msgs| encode_cliprdr_messages(&active_stage, msgs))
                                    .transpose()?;
                                if let Some(frame) = frame {
                                    write_cliprdr_frame(&mut writer, frame).await?;
                                }
                            }
                            continue;
                        }
                        if let Some(formats) = clipboard_state
                            .prepare_local_snapshot_advertisement(snapshot, force_init_list)
                        {
                            let frame = active_stage
                                .get_svc_processor_mut::<ValidatingCliprdrClient>()
                                .map(|c| c.initiate_copy(&formats))
                                .transpose()
                                .map_err(|e| format!("CLIPRDR initiate_copy failed: {e}"))?
                                .map(|msgs| encode_cliprdr_messages(&active_stage, msgs))
                                .transpose()?;
                            if let Some(frame) = frame {
                                write_cliprdr_frame(&mut writer, frame).await?;
                            }
                        }
                    }
                    ClipboardCommand::LocalFilesPrepared {
                        sequence,
                        result,
                        force_init_list,
                    } => {
                        match result {
                            Ok(entries) => {
                                if let Some(descriptors) = clipboard_state
                                    .prepare_local_files_advertisement(
                                        sequence,
                                        entries,
                                        force_init_list,
                                    )
                                {
                                    let frame = active_stage
                                        .get_svc_processor_mut::<ValidatingCliprdrClient>()
                                        .map(|c| c.initiate_file_copy(descriptors))
                                        .transpose()
                                        .map_err(|e| {
                                            format!("CLIPRDR initiate_file_copy failed: {e}")
                                        })?
                                        .map(|msgs| encode_cliprdr_messages(&active_stage, msgs))
                                        .transpose()?;
                                    if let Some(frame) = frame {
                                        write_cliprdr_frame(&mut writer, frame).await?;
                                    }
                                }
                            }
                            Err(err) => {
                                clipboard_state.emit_notice(
                                    DesktopClipboardNoticeSeverity::Warning,
                                    format!("Blocked local file clipboard copy: {err}"),
                                );
                            }
                        }
                    }
                    ClipboardCommand::LocalFileChunkRead {
                        stream_id,
                        snapshot_id,
                        file_index,
                        file_name,
                        offset,
                        expected_size,
                        result,
                    } => {
                        let resp = clipboard_state.complete_local_file_chunk(
                            stream_id,
                            snapshot_id,
                            file_index,
                            file_name,
                            offset,
                            expected_size,
                            result,
                        );
                        let frame = active_stage
                            .get_svc_processor_mut::<ValidatingCliprdrClient>()
                            .map(|c| c.submit_file_contents(resp))
                            .transpose()
                            .map_err(|e| format!("CLIPRDR submit_file_contents failed: {e}"))?
                            .map(|msgs| encode_cliprdr_messages(&active_stage, msgs))
                            .transpose()?;
                        if let Some(frame) = frame {
                            write_cliprdr_frame(&mut writer, frame).await?;
                        }
                    }
                    ClipboardCommand::RemoteFileChunkWritten {
                        transfer_id,
                        result,
                    } => {
                        clipboard_state.complete_remote_file_chunk(transfer_id, result);
                        drain_clipboard_actions(
                            &mut active_stage,
                            &mut writer,
                            &clipboard_state,
                            &clipboard_bridge,
                            &clipboard_cmd_tx,
                        )
                        .await?;
                    }
                    ClipboardCommand::ClearAdvertisedFormatList => {
                        if clipboard_state.is_ready() {
                            let frame = active_stage
                                .get_svc_processor_mut::<ValidatingCliprdrClient>()
                                .map(|c| c.initiate_copy(&[]))
                                .transpose()
                                .map_err(|e| format!("CLIPRDR clear FormatList failed: {e}"))?
                                .map(|msgs| encode_cliprdr_messages(&active_stage, msgs))
                                .transpose()?;
                            if let Some(frame) = frame {
                                write_cliprdr_frame(&mut writer, frame).await?;
                            }
                        }
                    }
                    ClipboardCommand::CancelTransfer => {
                        clipboard_state.cancel_transfer();
                    }
                }
            }
            _ = timeout_interval.tick(), if register_cliprdr => {
                let frame = active_stage
                    .get_svc_processor_mut::<ValidatingCliprdrClient>()
                    .map(|c| c.drive_timeouts())
                    .transpose()
                    .map_err(|e| format!("CLIPRDR drive_timeouts failed: {e}"))?
                    .map(|msgs| encode_cliprdr_messages(&active_stage, msgs))
                    .transpose()?;
                if let Some(frame) = frame {
                    write_cliprdr_frame(&mut writer, frame).await?;
                }
                drain_clipboard_actions(
                    &mut active_stage,
                    &mut writer,
                    &clipboard_state,
                    &clipboard_bridge,
                    &clipboard_cmd_tx,
                )
                .await?;
            }
            _ = tokio::time::sleep_until(monitor_ready_deadline),
                if register_cliprdr && !monitor_ready_timed_out && !clipboard_state.is_ready() =>
            {
                monitor_ready_timed_out = true;
                clipboard_state
                    .set_channel_state(DesktopClipboardChannelState::UnavailableByRemotePolicy);
                clipboard_state.emit_notice(
                    DesktopClipboardNoticeSeverity::Warning,
                    "Clipboard redirection (CLIPRDR) was not initialized by the remote server. Use Type Clipboard to paste text.",
                );
            }
        }
    }

    Ok(())
}

fn emit_dirty_rect(
    image: &DecodedImage,
    rect: ironrdp::pdu::geometry::InclusiveRectangle,
    framebuffer: &DesktopFrameBuffer,
    frame_tx: &mpsc::Sender<DesktopFrameUpdate>,
) {
    let img_w = u32::from(image.width());
    let img_h = u32::from(image.height());
    let x = u32::from(rect.left).min(img_w.saturating_sub(1));
    let y = u32::from(rect.top).min(img_h.saturating_sub(1));
    let right = u32::from(rect.right).min(img_w.saturating_sub(1));
    let bottom = u32::from(rect.bottom).min(img_h.saturating_sub(1));
    if right < x || bottom < y {
        return;
    }
    let rect_w = right - x + 1;
    let rect_h = bottom - y + 1;
    let src = image.data();
    let img_stride = (img_w as usize) * 4;
    let rect_stride = (rect_w as usize) * 4;
    let mut pixels = vec![0_u8; rect_stride * (rect_h as usize)];

    for row in 0..rect_h as usize {
        let src_off = ((y as usize) + row) * img_stride + (x as usize) * 4;
        let dst_off = row * rect_stride;
        if src_off + rect_stride <= src.len() {
            pixels[dst_off..dst_off + rect_stride]
                .copy_from_slice(&src[src_off..src_off + rect_stride]);
        }
    }

    framebuffer.blit_bgra(x, y, rect_w, rect_h, &pixels);
    let _ = frame_tx.try_send(DesktopFrameUpdate {
        x,
        y,
        width: rect_w,
        height: rect_h,
        format: DesktopFrameFormat::Bgra8,
        pixels: Bytes::from(pixels),
    });
}

fn translate_input_event(ev: DesktopInputEvent, width: u32, height: u32) -> Vec<Operation> {
    match ev {
        DesktopInputEvent::PointerMove { x, y } => {
            let (cx, cy) = clamp_pointer(x, y, width, height);
            vec![Operation::MouseMove(MousePosition { x: cx, y: cy })]
        }
        DesktopInputEvent::PointerButton {
            button,
            pressed,
            x,
            y,
        } => {
            let (cx, cy) = clamp_pointer(x, y, width, height);
            let btn = match button {
                1 => RdpMouseButton::Left,
                2 => RdpMouseButton::Right,
                3 => RdpMouseButton::Middle,
                _ => RdpMouseButton::Left,
            };
            vec![
                Operation::MouseMove(MousePosition { x: cx, y: cy }),
                if pressed {
                    Operation::MouseButtonPressed(btn)
                } else {
                    Operation::MouseButtonReleased(btn)
                },
            ]
        }
        DesktopInputEvent::PointerScroll { delta_x, delta_y } => {
            let mut ops = Vec::new();
            if delta_y != 0 {
                ops.push(Operation::WheelRotations(WheelRotations {
                    is_vertical: true,
                    rotation_units: (delta_y.clamp(-10, 10) * 120) as i16,
                }));
            }
            if delta_x != 0 {
                ops.push(Operation::WheelRotations(WheelRotations {
                    is_vertical: false,
                    rotation_units: (delta_x.clamp(-10, 10) * 120) as i16,
                }));
            }
            ops
        }
        DesktopInputEvent::Key { scancode, pressed } => {
            let sc = Scancode::from_u16(scancode as u16);
            vec![if pressed {
                Operation::KeyPressed(sc)
            } else {
                Operation::KeyReleased(sc)
            }]
        }
        DesktopInputEvent::ClipboardText(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use pipit_core::DesktopScalingMode;

    use super::*;

    fn sample_rdp_config() -> RdpConfig {
        RdpConfig {
            hostname: "192.168.123.3".to_string(),
            port: 3389,
            username: "administrator".to_string(),
            password: None,
            domain: None,
            enable_nla: true,
            scaling_mode: DesktopScalingMode::FitToPane,
            via_ssh_jump: None,
            clipboard_mode: None,
            clipboard_file_transfer: None,
            map_cmd_clipboard_shortcuts: None,
        }
    }

    #[test]
    fn rdp_session_exposes_frame_rx_and_translates_input() {
        let sess = RdpSession::new(sample_rdp_config(), 1280, 720);
        assert!(sess.take_frame_rx().is_some());
        assert!(sess.take_frame_rx().is_none());
        assert!(sess.take_clipboard_event_rx().is_some());
        assert!(sess.take_clipboard_event_rx().is_none());
        assert_eq!(
            sess.clipboard_status().unwrap().channel_state,
            DesktopClipboardChannelState::Pending
        );

        let ops = translate_input_event(
            DesktopInputEvent::Key {
                scancode: 0xE053,
                pressed: true,
            },
            1280,
            720,
        );
        assert_eq!(ops.len(), 1);
    }

    #[test]
    fn disabled_connect_policy_omits_channel_and_rejects_reenable() {
        let policy = ResolvedRdpClipboardPolicy::default()
            .with_modes(RdpClipboardMode::Disabled, RdpClipboardFileMode::Disabled);
        let sess = RdpSession::new_with_policy(sample_rdp_config(), 1280, 720, policy);
        let status = sess.clipboard_status().unwrap();
        assert_eq!(status.channel_state, DesktopClipboardChannelState::Disabled);
        assert!(!sess.clipboard_shared_state().channel_registered());
        assert!(
            sess.set_clipboard_policy(
                RdpClipboardMode::Bidirectional,
                RdpClipboardFileMode::Disabled
            )
            .is_err()
        );
    }

    #[test]
    fn rdp_cert_fingerprint_is_deterministic_sha256_base64() {
        let der = b"sample-rdp-cert-der";
        let (fp1, b64_1) = rdp_cert_fingerprint_sha256(der);
        let (fp2, b64_2) = rdp_cert_fingerprint_sha256(der);
        assert_eq!(fp1, fp2);
        assert_eq!(b64_1, b64_2);
        assert!(fp1.starts_with("SHA256:"));
        assert!(!fp1.ends_with('='));
        let (fp_other, _) = rdp_cert_fingerprint_sha256(b"other-rdp-cert-der");
        assert_ne!(fp1, fp_other);
    }

    #[test]
    fn type_clipboard_generates_unicode_and_xt_scancodes_and_enforces_cap() {
        assert_eq!(prepare_type_clipboard_text("", 10).unwrap(), None);
        let norm = prepare_type_clipboard_text("a\r\n中\t!", 10)
            .unwrap()
            .unwrap();
        assert_eq!(norm, "a\n中\t!");
        let batches = type_clipboard_operations(&norm);
        assert_eq!(batches.len(), 5);
        assert!(matches!(
            batches[0].as_slice(),
            [
                Operation::UnicodeKeyPressed('a'),
                Operation::UnicodeKeyReleased('a')
            ]
        ));
        assert!(matches!(
            batches[1].as_slice(),
            [Operation::KeyPressed(p), Operation::KeyReleased(r)]
                if p.as_u16() == XT_SCANCODE_ENTER && r.as_u16() == XT_SCANCODE_ENTER
        ));
        assert!(matches!(
            batches[2].as_slice(),
            [
                Operation::UnicodeKeyPressed('中'),
                Operation::UnicodeKeyReleased('中')
            ]
        ));
        assert!(matches!(
            batches[3].as_slice(),
            [Operation::KeyPressed(p), Operation::KeyReleased(r)]
                if p.as_u16() == XT_SCANCODE_TAB && r.as_u16() == XT_SCANCODE_TAB
        ));
        assert!(matches!(
            batches[4].as_slice(),
            [
                Operation::UnicodeKeyPressed('!'),
                Operation::UnicodeKeyReleased('!')
            ]
        ));

        // Over-limit text is rejected without silent truncation.
        let policy = ResolvedRdpClipboardPolicy {
            max_type_clipboard_chars: 4,
            ..ResolvedRdpClipboardPolicy::default()
        };
        let sess = RdpSession::new_with_policy(sample_rdp_config(), 800, 600, policy);
        let mut rx = sess.take_clipboard_event_rx().unwrap();
        let err = sess.type_clipboard_text("12345".to_string()).unwrap_err();
        assert!(matches!(err, CoreError::Transport(_)));
        let ev = rx.try_recv().unwrap();
        assert!(matches!(
            ev,
            DesktopClipboardEvent::Notice {
                severity: DesktopClipboardNoticeSeverity::Warning,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn type_clipboard_cancels_immediately_on_user_keystroke() {
        let policy = ResolvedRdpClipboardPolicy {
            max_type_clipboard_chars: 1000,
            ..ResolvedRdpClipboardPolicy::default()
        };
        let sess = RdpSession::new_with_policy(sample_rdp_config(), 800, 600, policy);
        let (op_tx, mut op_rx) = mpsc::channel(64);
        let closed = Arc::new(AtomicBool::new(false));
        let (cancel_tx, cancel_rx) = watch::channel(1_u64);
        let batches = type_clipboard_operations("abcdefghij");

        let task = tokio::spawn(dispatch_type_clipboard_ops(
            batches,
            op_tx,
            cancel_rx,
            1,
            closed,
            Duration::from_millis(50),
        ));

        // Receive first character, then cancel as a user keystroke would.
        let first = op_rx.recv().await.unwrap();
        assert!(matches!(
            first.as_slice(),
            [
                Operation::UnicodeKeyPressed('a'),
                Operation::UnicodeKeyReleased('a')
            ]
        ));
        let _ = cancel_tx.send(2);
        task.await.unwrap();
        assert!(op_rx.try_recv().is_err());

        // Also ensure RdpSession::send_input(Key) bumps the generation counter.
        let before = sess.type_clipboard_gen.load(Ordering::Acquire);
        sess.send_input(DesktopInputEvent::Key {
            scancode: 0x1E,
            pressed: true,
        })
        .unwrap();
        assert!(sess.type_clipboard_gen.load(Ordering::Acquire) > before);
    }

    #[test]
    fn build_connector_config_disables_software_pointer_to_avoid_double_cursor() {
        let cfg = build_connector_config(&sample_rdp_config(), 1280, 720);
        assert!(!cfg.enable_server_pointer);
        assert!(!cfg.pointer_software_rendering);
    }
}
