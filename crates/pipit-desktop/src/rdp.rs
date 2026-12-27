use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use sha2::Digest as _;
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
use ironrdp::session::{ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{FramedWrite as _, NetworkClient, TokioFramed, split_tokio_framed};
use parking_lot::Mutex;
use pipit_core::{
    CoreError, CoreResult, DesktopFrameFormat, DesktopFrameUpdate, DesktopGeometry,
    DesktopInputEvent, DesktopTransport, RdpConfig, SessionState,
};
use tokio::net::TcpStream;
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls;
use tracing::{info, warn};

use crate::framebuffer::{
    DesktopFrameBuffer, MAX_FB_HEIGHT, MAX_FB_PIXELS, MAX_FB_WIDTH, clamp_pointer,
};
use crate::vnc::DesktopStateCallback;

/// Key type identifier stored in Vault `known_hosts` for RDP TLS certificates.
pub const RDP_TLS_KEY_TYPE: &str = "rdp-tls-sha256";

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
    dyn Fn(RdpServerCert) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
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
    frame_tx: Mutex<Option<mpsc::Sender<DesktopFrameUpdate>>>,
    frame_rx: Mutex<Option<mpsc::Receiver<DesktopFrameUpdate>>>,
    input_tx: mpsc::UnboundedSender<DesktopInputEvent>,
    input_rx: Mutex<Option<mpsc::UnboundedReceiver<DesktopInputEvent>>>,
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
    /// Create an `RdpSession` ready to be registered and started via [`Self::start`].
    pub fn new(config: RdpConfig, width: u32, height: u32) -> Arc<Self> {
        let (frame_tx, frame_rx) = mpsc::channel(64);
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (close_tx, _) = watch::channel(false);
        Arc::new(Self {
            config,
            framebuffer: DesktopFrameBuffer::new(width, height),
            last_clipboard: Mutex::new(None),
            frame_tx: Mutex::new(Some(frame_tx)),
            frame_rx: Mutex::new(Some(frame_rx)),
            input_tx,
            input_rx: Mutex::new(Some(input_rx)),
            cert_verifier: Mutex::new(None),
            closed: Arc::new(AtomicBool::new(false)),
            close_tx,
        })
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
        let config = self.config.clone();
        let framebuffer = Arc::clone(&self.framebuffer);
        let cert_verifier = self.cert_verifier.lock().clone();
        let closed = Arc::clone(&self.closed);
        let close_rx = self.close_tx.subscribe();

        tokio_handle.spawn(async move {
            on_state(SessionState::Connecting);
            match run_rdp_client(
                config,
                framebuffer,
                frame_tx,
                input_rx,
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
}

impl DesktopTransport for RdpSession {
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
        let _ = self.close_tx.send(true);
        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        "RDP"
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
) -> Result<(tokio_rustls::client::TlsStream<TcpStream>, Vec<u8>, RdpServerCert), String> {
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
        client_name: "pipit-term".to_owned(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".to_owned(),
        #[cfg(windows)]
        platform: MajorPlatformType::WINDOWS,
        #[cfg(target_os = "macos")]
        platform: MajorPlatformType::MACINTOSH,
        #[cfg(not(any(windows, target_os = "macos")))]
        platform: MajorPlatformType::UNIX,
        enable_server_pointer: true,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        compression_type: None,
        pointer_software_rendering: true,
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

#[allow(clippy::too_many_arguments)]
async fn run_rdp_client(
    config: RdpConfig,
    framebuffer: Arc<DesktopFrameBuffer>,
    frame_tx: mpsc::Sender<DesktopFrameUpdate>,
    mut input_rx: mpsc::UnboundedReceiver<DesktopInputEvent>,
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
    info!(%addr, user = %config.username, nla = config.enable_nla, "Connecting to RDP server");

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
            }
            maybe_ev = input_rx.recv() => {
                let Some(ev) = maybe_ev else { break };
                let ops = translate_input_event(ev, u32::from(image.width()), u32::from(image.height()));
                if ops.is_empty() {
                    continue;
                }
                let fastpath_events = input_db.apply(ops);
                if fastpath_events.is_empty() {
                    continue;
                }
                let outputs = active_stage
                    .process_fastpath_input(&mut image, &fastpath_events)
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
                            emit_dirty_rect(&image, rect, &framebuffer, &frame_tx);
                        }
                        ActiveStageOutput::Terminate(_) => return Ok(()),
                        _ => {}
                    }
                }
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

    #[test]
    fn rdp_session_exposes_frame_rx_and_translates_input() {
        let cfg = RdpConfig {
            hostname: "192.168.123.3".to_string(),
            port: 3389,
            username: "administrator".to_string(),
            password: None,
            domain: None,
            enable_nla: true,
            scaling_mode: DesktopScalingMode::FitToPane,
            via_ssh_jump: None,
        };
        let sess = RdpSession::new(cfg, 1280, 720);
        assert!(sess.take_frame_rx().is_some());
        assert!(sess.take_frame_rx().is_none());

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
}
