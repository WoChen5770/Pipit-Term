use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use parking_lot::Mutex;
use pipit_core::{
    CoreError, CoreResult, DesktopFrameFormat, DesktopFrameUpdate, DesktopGeometry,
    DesktopInputEvent, DesktopTransport, SessionState, VncConfig,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use crate::des::vnc_encrypt_challenge;
use crate::framebuffer::{
    DesktopFrameBuffer, MAX_FB_HEIGHT, MAX_FB_PIXELS, MAX_FB_WIDTH, clamp_pointer,
};

const RFB_ENC_RAW: i32 = 0;
const RFB_ENC_COPYRECT: i32 = 1;
const RFB_ENC_DESKTOP_SIZE: i32 = -223;
const MAX_RFB_STRING_BYTES: usize = 16 * 1024 * 1024;
const MAX_RFB_STRING_KEEP: usize = 65_536;
const MAX_CLIENT_CUT_TEXT_BYTES: usize = 1024 * 1024;

fn validate_vnc_dims(w: u32, h: u32, label: &str) -> Result<usize, String> {
    if w > MAX_FB_WIDTH || h > MAX_FB_HEIGHT {
        return Err(format!(
            "VNC {label} dimensions {w}x{h} exceed maximum {MAX_FB_WIDTH}x{MAX_FB_HEIGHT}"
        ));
    }
    let pixels = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| format!("VNC {label} dimensions overflow"))?;
    if pixels > MAX_FB_PIXELS {
        return Err(format!(
            "VNC {label} pixel count {pixels} exceeds maximum {MAX_FB_PIXELS}"
        ));
    }
    pixels
        .checked_mul(4)
        .ok_or_else(|| format!("VNC {label} buffer size overflow"))
}

/// Callback invoked when a graphical desktop session transitions lifecycle state.
pub type DesktopStateCallback = Arc<dyn Fn(SessionState) + Send + Sync>;

/// Real async VNC (RFB 3.3 / 3.7 / 3.8) graphical desktop session implementing `DesktopTransport`.
pub struct VncSession {
    config: VncConfig,
    framebuffer: Arc<DesktopFrameBuffer>,
    last_clipboard: Mutex<Option<String>>,
    frame_tx: Mutex<Option<mpsc::Sender<DesktopFrameUpdate>>>,
    frame_rx: Mutex<Option<mpsc::Receiver<DesktopFrameUpdate>>>,
    input_tx: mpsc::UnboundedSender<DesktopInputEvent>,
    input_rx: Mutex<Option<mpsc::UnboundedReceiver<DesktopInputEvent>>>,
    closed: Arc<AtomicBool>,
    close_tx: watch::Sender<bool>,
}

impl Drop for VncSession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

impl VncSession {
    /// Create a `VncSession` ready to be registered and started via [`Self::start`].
    pub fn new(config: VncConfig, width: u32, height: u32) -> Arc<Self> {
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
            closed: Arc::new(AtomicBool::new(false)),
            close_tx,
        })
    }

    /// Start the real async RFB 3.8 TCP connection and stream live BGRA8888 frames.
    pub fn start(self: &Arc<Self>, tokio_handle: &TokioHandle, on_state: DesktopStateCallback) {
        let Some(frame_tx) = self.frame_tx.lock().take() else {
            return;
        };
        let Some(input_rx) = self.input_rx.lock().take() else {
            return;
        };
        let config = self.config.clone();
        let framebuffer = Arc::clone(&self.framebuffer);
        let closed = Arc::clone(&self.closed);
        let close_rx = self.close_tx.subscribe();
        let session_clip = Arc::downgrade(self);

        tokio_handle.spawn(async move {
            on_state(SessionState::Connecting);
            match run_vnc_client(
                config,
                framebuffer,
                frame_tx,
                input_rx,
                Arc::clone(&closed),
                close_rx,
                Arc::clone(&on_state),
                session_clip,
            )
            .await
            {
                Ok(()) => {
                    if !closed.load(Ordering::Acquire) {
                        on_state(SessionState::Disconnected {
                            reason: Some("VNC server closed connection".to_string()),
                        });
                    }
                }
                Err(err) => {
                    warn!("VNC session ended with error: {err}");
                    if !closed.load(Ordering::Acquire) {
                        on_state(SessionState::Disconnected { reason: Some(err) });
                    }
                }
            }
        });
    }

    pub fn config(&self) -> &VncConfig {
        &self.config
    }

    pub fn framebuffer(&self) -> &Arc<DesktopFrameBuffer> {
        &self.framebuffer
    }

    pub fn last_clipboard(&self) -> Option<String> {
        self.last_clipboard.lock().clone()
    }

    /// Encode an RFB 3.8 `PointerEvent` (type 5) with clamped coordinates.
    pub fn encode_rfb_pointer(&self, button_mask: u8, x: i32, y: i32) -> [u8; 6] {
        let g = self.framebuffer.geometry();
        let (cx, cy) = clamp_pointer(x, y, g.width, g.height);
        let xb = cx.to_be_bytes();
        let yb = cy.to_be_bytes();
        [5, button_mask, xb[0], xb[1], yb[0], yb[1]]
    }

    /// Encode an RFB 3.8 `KeyEvent` (type 4).
    pub fn encode_rfb_key(keysym: u32, pressed: bool) -> [u8; 8] {
        let kb = keysym.to_be_bytes();
        [4, u8::from(pressed), 0, 0, kb[0], kb[1], kb[2], kb[3]]
    }
}

impl DesktopTransport for VncSession {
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
        "VNC"
    }
}

async fn wait_for_close(close_rx: &mut watch::Receiver<bool>) {
    let _ = close_rx.wait_for(|&closed| closed).await;
}

#[allow(clippy::too_many_arguments)]
async fn run_vnc_client(
    config: VncConfig,
    framebuffer: Arc<DesktopFrameBuffer>,
    frame_tx: mpsc::Sender<DesktopFrameUpdate>,
    mut input_rx: mpsc::UnboundedReceiver<DesktopInputEvent>,
    closed: Arc<AtomicBool>,
    mut close_rx: watch::Receiver<bool>,
    on_state: DesktopStateCallback,
    session_ref: std::sync::Weak<VncSession>,
) -> Result<(), String> {
    let addr = if config.hostname.contains(':') && !config.hostname.starts_with('[') {
        format!("[{}]:{}", config.hostname, config.port)
    } else {
        format!("{}:{}", config.hostname, config.port)
    };
    info!(%addr, "Connecting to VNC server");

    if *close_rx.borrow() || closed.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut stream = tokio::select! {
        _ = wait_for_close(&mut close_rx) => return Ok(()),
        res = tokio::time::timeout(
            Duration::from_secs(10),
            TcpStream::connect((config.hostname.as_str(), config.port)),
        ) => {
            res.map_err(|_| format!("Connection timed out connecting to {addr}"))?
                .map_err(|e| format!("Failed to connect to {addr}: {e}"))?
        }
    };
    let _ = stream.set_nodelay(true);

    let (fb_w, fb_h) = tokio::select! {
        _ = wait_for_close(&mut close_rx) => return Ok(()),
        res = tokio::time::timeout(Duration::from_secs(20), vnc_handshake(&mut stream, &config, &addr)) => {
            res.map_err(|_| format!("VNC handshake timed out for {addr}"))??
        }
    };
    framebuffer.resize(fb_w, fb_h);

    on_state(SessionState::Running);

    let (mut reader, mut writer) = stream.into_split();
    let (req_tx, mut req_rx) = mpsc::channel::<(bool, u16, u16)>(4);

    // Writer task: forwards pointer/keyboard/clipboard + FramebufferUpdateRequests
    let writer_fb = Arc::clone(&framebuffer);
    let writer_closed = Arc::clone(&closed);
    let mut writer_close = close_rx.clone();
    let writer_task = tokio::spawn(async move {
        let mut button_mask: u8 = 0;
        let mut last_pos = (0_i32, 0_i32);
        loop {
            if *writer_close.borrow() || writer_closed.load(Ordering::Acquire) {
                break;
            }
            tokio::select! {
                _ = wait_for_close(&mut writer_close) => break,
                Some((incremental, w, h)) = req_rx.recv() => {
                    if send_fb_update_request(&mut writer, incremental, 0, 0, w, h).await.is_err() {
                        break;
                    }
                }
                maybe_ev = input_rx.recv() => {
                    let Some(ev) = maybe_ev else { break };
                    if writer_closed.load(Ordering::Acquire) {
                        break;
                    }
                    let g = writer_fb.geometry();
                    match ev {
                        DesktopInputEvent::PointerMove { x, y } => {
                            last_pos = (x, y);
                            let (cx, cy) = clamp_pointer(x, y, g.width, g.height);
                            let xb = cx.to_be_bytes();
                            let yb = cy.to_be_bytes();
                            if writer.write_all(&[5, button_mask, xb[0], xb[1], yb[0], yb[1]]).await.is_err() {
                                break;
                            }
                        }
                        DesktopInputEvent::PointerButton { button, pressed, x, y } => {
                            last_pos = (x, y);
                            let bit = match button {
                                1 => 1 << 0, // Left
                                3 => 1 << 1, // Middle
                                2 => 1 << 2, // Right
                                _ => 0,
                            };
                            if pressed {
                                button_mask |= bit;
                            } else {
                                button_mask &= !bit;
                            }
                            let (cx, cy) = clamp_pointer(x, y, g.width, g.height);
                            let xb = cx.to_be_bytes();
                            let yb = cy.to_be_bytes();
                            if writer.write_all(&[5, button_mask, xb[0], xb[1], yb[0], yb[1]]).await.is_err() {
                                break;
                            }
                        }
                        DesktopInputEvent::PointerScroll { delta_x, delta_y } => {
                            let (cx, cy) = clamp_pointer(last_pos.0, last_pos.1, g.width, g.height);
                            let xb = cx.to_be_bytes();
                            let yb = cy.to_be_bytes();
                            let wheel_bit = if delta_y > 0 {
                                1 << 3 // scroll up (button 4)
                            } else if delta_y < 0 {
                                1 << 4 // scroll down (button 5)
                            } else if delta_x < 0 {
                                1 << 5 // scroll left (button 6)
                            } else if delta_x > 0 {
                                1 << 6 // scroll right (button 7)
                            } else {
                                0
                            };
                            if wheel_bit != 0 {
                                let down = [5, button_mask | wheel_bit, xb[0], xb[1], yb[0], yb[1]];
                                let up = [5, button_mask, xb[0], xb[1], yb[0], yb[1]];
                                if writer.write_all(&down).await.is_err() || writer.write_all(&up).await.is_err() {
                                    break;
                                }
                            }
                        }
                        DesktopInputEvent::Key { scancode, pressed } => {
                            if let Some(keysym) = xt_scancode_to_x11_keysym(scancode) {
                                let pkt = VncSession::encode_rfb_key(keysym, pressed);
                                if writer.write_all(&pkt).await.is_err() {
                                    break;
                                }
                            }
                        }
                        DesktopInputEvent::ClipboardText(text) => {
                            let max_len = text.len().min(MAX_CLIENT_CUT_TEXT_BYTES);
                            let mut end = max_len;
                            while end > 0 && !text.is_char_boundary(end) {
                                end -= 1;
                            }
                            let bytes = &text.as_bytes()[..end];
                            let mut pkt = Vec::with_capacity(8 + bytes.len());
                            pkt.extend_from_slice(&[6, 0, 0, 0]);
                            pkt.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                            pkt.extend_from_slice(bytes);
                            if writer.write_all(&pkt).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        }
    });

    // Reader loop: decodes FramebufferUpdate, SetColourMapEntries, Bell, ServerCutText
    let mut cur_w = fb_w.max(1) as u16;
    let mut cur_h = fb_h.max(1) as u16;
    let read_loop = async {
        'reader: loop {
            if closed.load(Ordering::Acquire) {
                break Ok(());
            }
            let msg_type = match reader.read_u8().await {
                Ok(t) => t,
                Err(e) => break Err(format!("VNC read error: {e}")),
            };

            match msg_type {
                0 => {
                    // FramebufferUpdate
                    let _pad = reader.read_u8().await.map_err(|e| e.to_string())?;
                    let num_rects = reader.read_u16().await.map_err(|e| e.to_string())?;
                    let mut need_full_refresh = false;
                    for _ in 0..num_rects {
                        let x = reader.read_u16().await.map_err(|e| e.to_string())? as u32;
                        let y = reader.read_u16().await.map_err(|e| e.to_string())? as u32;
                        let w = reader.read_u16().await.map_err(|e| e.to_string())? as u32;
                        let h = reader.read_u16().await.map_err(|e| e.to_string())? as u32;
                        let enc = reader.read_i32().await.map_err(|e| e.to_string())?;

                        match enc {
                            RFB_ENC_RAW => {
                                let byte_len = match validate_vnc_dims(w, h, "raw rect") {
                                    Ok(n) => n,
                                    Err(e) => break 'reader Err(e),
                                };
                                let mut buf = vec![0_u8; byte_len];
                                reader
                                    .read_exact(&mut buf)
                                    .await
                                    .map_err(|e| format!("VNC raw rect read failed: {e}"))?;
                                // Ensure alpha channel is 255 for opaque rendering
                                for px in buf.as_chunks_mut::<4>().0 {
                                    px[3] = 255;
                                }
                                framebuffer.blit_bgra(x, y, w, h, &buf);
                                let _ = frame_tx.try_send(DesktopFrameUpdate {
                                    x,
                                    y,
                                    width: w,
                                    height: h,
                                    format: DesktopFrameFormat::Bgra8,
                                    pixels: Bytes::from(buf),
                                });
                            }
                            RFB_ENC_COPYRECT => {
                                if let Err(e) = validate_vnc_dims(w, h, "CopyRect") {
                                    break 'reader Err(e);
                                }
                                let src_x =
                                    reader.read_u16().await.map_err(|e| e.to_string())? as u32;
                                let src_y =
                                    reader.read_u16().await.map_err(|e| e.to_string())? as u32;
                                let rect = framebuffer.copy_rect(src_x, src_y, x, y, w, h);
                                let _ = frame_tx.try_send(DesktopFrameUpdate {
                                    x,
                                    y,
                                    width: w,
                                    height: h,
                                    format: DesktopFrameFormat::Bgra8,
                                    pixels: Bytes::from(rect),
                                });
                            }
                            RFB_ENC_DESKTOP_SIZE => {
                                let new_w = w.max(1);
                                let new_h = h.max(1);
                                if let Err(e) = validate_vnc_dims(new_w, new_h, "DesktopSize") {
                                    break 'reader Err(e);
                                }
                                cur_w = new_w as u16;
                                cur_h = new_h as u16;
                                framebuffer.resize(new_w, new_h);
                                need_full_refresh = true;
                            }
                            other => {
                                break 'reader Err(format!("Unsupported VNC encoding: {other}"));
                            }
                        }
                    }
                    // Request full refresh after DesktopSize resize (framebuffer was zeroed), otherwise incremental.
                    if req_tx
                        .send((!need_full_refresh, cur_w, cur_h))
                        .await
                        .is_err()
                    {
                        break 'reader Err("VNC writer task closed".to_string());
                    }
                }
                1 => {
                    // SetColourMapEntries
                    let _pad = reader.read_u8().await.map_err(|e| e.to_string())?;
                    let _first = reader.read_u16().await.map_err(|e| e.to_string())?;
                    let count = reader.read_u16().await.map_err(|e| e.to_string())? as usize;
                    let mut skip = vec![0_u8; count * 6];
                    reader
                        .read_exact(&mut skip)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                2 => {
                    // Bell — no payload
                }
                3 => {
                    // ServerCutText
                    let mut pad = [0_u8; 3];
                    reader
                        .read_exact(&mut pad)
                        .await
                        .map_err(|e| e.to_string())?;
                    let text = read_rfb_string(&mut reader)
                        .await
                        .map_err(|e| e.to_string())?;
                    if let Some(sess) = session_ref.upgrade() {
                        *sess.last_clipboard.lock() = Some(text);
                    }
                }
                other => {
                    break Err(format!("Unexpected VNC server message type: {other}"));
                }
            }
        }
    };
    let res = tokio::select! {
        _ = wait_for_close(&mut close_rx) => Ok(()),
        r = read_loop => r,
    };

    writer_task.abort();
    res
}

async fn vnc_handshake(
    stream: &mut TcpStream,
    config: &VncConfig,
    addr: &str,
) -> Result<(u32, u32), String> {
    // 1. ProtocolVersion handshake
    let mut ver_buf = [0_u8; 12];
    stream
        .read_exact(&mut ver_buf)
        .await
        .map_err(|e| format!("RFB version read failed: {e}"))?;
    let server_ver = String::from_utf8_lossy(&ver_buf);
    if !server_ver.starts_with("RFB ") {
        return Err(format!("Not a VNC server (banner: {})", server_ver.trim()));
    }
    let minor: u32 = server_ver
        .get(8..11)
        .and_then(|s| s.parse().ok())
        .unwrap_or(8);
    let client_ver = if minor >= 8 {
        b"RFB 003.008\n"
    } else if minor >= 7 {
        b"RFB 003.007\n"
    } else {
        b"RFB 003.003\n"
    };
    stream
        .write_all(client_ver)
        .await
        .map_err(|e| format!("RFB version write failed: {e}"))?;

    // 2. Security negotiation
    let has_password = config
        .password
        .as_ref()
        .is_some_and(|s| !s.expose().is_empty());
    let chosen_sec = if minor >= 7 {
        let count = stream
            .read_u8()
            .await
            .map_err(|e| format!("RFB security types read failed: {e}"))?;
        if count == 0 {
            let reason = read_rfb_string(stream).await.unwrap_or_default();
            return Err(format!("VNC server rejected connection: {reason}"));
        }
        let mut types = vec![0_u8; count as usize];
        stream
            .read_exact(&mut types)
            .await
            .map_err(|e| format!("RFB security types list read failed: {e}"))?;
        let sec = if has_password {
            if types.contains(&2) {
                2_u8
            } else {
                return Err(format!(
                    "VNC server does not offer VNCAuth (type 2) required for configured password: {types:?}"
                ));
            }
        } else if types.contains(&1) {
            1_u8
        } else if types.contains(&2) {
            2_u8
        } else {
            return Err(format!(
                "VNC server requires unsupported security types: {types:?}"
            ));
        };
        stream
            .write_u8(sec)
            .await
            .map_err(|e| format!("RFB security selection write failed: {e}"))?;
        sec
    } else {
        let sec = stream
            .read_u32()
            .await
            .map_err(|e| format!("RFB 3.3 security type read failed: {e}"))?;
        if sec == 0 {
            let reason = read_rfb_string(stream).await.unwrap_or_default();
            return Err(format!("VNC server rejected connection: {reason}"));
        }
        if sec != 1 && sec != 2 {
            return Err(format!(
                "VNC server requires unsupported RFB 3.3 security type: {sec}"
            ));
        }
        if sec == 1 && has_password {
            return Err(
                "VNC server offered unauthenticated security type (None) while a password is configured"
                    .to_string(),
            );
        }
        sec as u8
    };

    if chosen_sec == 2 {
        let mut challenge = [0_u8; 16];
        stream
            .read_exact(&mut challenge)
            .await
            .map_err(|e| format!("VNCAuth challenge read failed: {e}"))?;
        let pw = config.password.as_ref().map(|s| s.expose()).unwrap_or("");
        let response = vnc_encrypt_challenge(&challenge, pw);
        stream
            .write_all(&response)
            .await
            .map_err(|e| format!("VNCAuth response write failed: {e}"))?;
    }

    // SecurityResult (always present in 3.8, or for VncAuth in 3.3/3.7)
    if minor >= 8 || chosen_sec == 2 {
        let sec_result = stream
            .read_u32()
            .await
            .map_err(|e| format!("VNC SecurityResult read failed: {e}"))?;
        if sec_result != 0 {
            let reason = if minor >= 8 {
                read_rfb_string(stream).await.unwrap_or_default()
            } else {
                "Authentication failed".to_string()
            };
            return Err(format!("VNC authentication failed: {reason}"));
        }
    }

    // 3. ClientInit (shared = 1)
    stream
        .write_u8(1)
        .await
        .map_err(|e| format!("VNC ClientInit write failed: {e}"))?;

    // 4. ServerInit
    let fb_w = stream
        .read_u16()
        .await
        .map_err(|e| format!("VNC ServerInit width read failed: {e}"))? as u32;
    let fb_h = stream
        .read_u16()
        .await
        .map_err(|e| format!("VNC ServerInit height read failed: {e}"))? as u32;
    let mut pf = [0_u8; 16];
    stream
        .read_exact(&mut pf)
        .await
        .map_err(|e| format!("VNC ServerInit pixel format read failed: {e}"))?;
    let desktop_name = read_rfb_string(stream).await.unwrap_or_default();
    info!(%addr, fb_w, fb_h, %desktop_name, "VNC session initialized");

    let fb_w = fb_w.max(1);
    let fb_h = fb_h.max(1);
    validate_vnc_dims(fb_w, fb_h, "ServerInit")?;

    // 5. SetPixelFormat: 32bpp little-endian BGRA8888 (B=0, G=8, R=16)
    let set_pf: [u8; 20] = [
        0, 0, 0, 0,  // msg type 0 + 3 padding
        32, // bits-per-pixel
        24, // depth
        0,  // big-endian = false
        1,  // true-colour = true
        0, 255, // red-max = 255
        0, 255, // green-max = 255
        0, 255, // blue-max = 255
        16,  // red-shift
        8,   // green-shift
        0,   // blue-shift
        0, 0, 0, // padding
    ];
    stream
        .write_all(&set_pf)
        .await
        .map_err(|e| format!("VNC SetPixelFormat write failed: {e}"))?;

    // 6. SetEncodings: Raw, CopyRect, DesktopSize
    let encodings = [RFB_ENC_RAW, RFB_ENC_COPYRECT, RFB_ENC_DESKTOP_SIZE];
    let mut enc_msg = Vec::with_capacity(4 + encodings.len() * 4);
    enc_msg.extend_from_slice(&[2, 0]);
    enc_msg.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
    for enc in encodings {
        enc_msg.extend_from_slice(&enc.to_be_bytes());
    }
    stream
        .write_all(&enc_msg)
        .await
        .map_err(|e| format!("VNC SetEncodings write failed: {e}"))?;

    // Request initial full framebuffer update
    send_fb_update_request(stream, false, 0, 0, fb_w as u16, fb_h as u16)
        .await
        .map_err(|e| format!("VNC initial FramebufferUpdateRequest failed: {e}"))?;

    Ok((fb_w, fb_h))
}

async fn read_rfb_string<R: AsyncReadExt + Unpin>(
    reader: &mut R,
) -> Result<String, std::io::Error> {
    let len = reader.read_u32().await? as usize;
    if len > MAX_RFB_STRING_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("RFB string length {len} exceeds maximum {MAX_RFB_STRING_BYTES}"),
        ));
    }
    let keep = len.min(MAX_RFB_STRING_KEEP);
    let mut buf = vec![0_u8; keep];
    reader.read_exact(&mut buf).await?;
    let mut remaining = len - keep;
    if remaining > 0 {
        let mut discard = [0_u8; 4096];
        while remaining > 0 {
            let chunk = remaining.min(discard.len());
            reader.read_exact(&mut discard[..chunk]).await?;
            remaining -= chunk;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn send_fb_update_request<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    incremental: bool,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
) -> Result<(), std::io::Error> {
    let mut buf = [0_u8; 10];
    buf[0] = 3; // FramebufferUpdateRequest
    buf[1] = u8::from(incremental);
    buf[2..4].copy_from_slice(&x.to_be_bytes());
    buf[4..6].copy_from_slice(&y.to_be_bytes());
    buf[6..8].copy_from_slice(&w.to_be_bytes());
    buf[8..10].copy_from_slice(&h.to_be_bytes());
    writer.write_all(&buf).await
}

/// Translate an XT scancode (used in `DesktopInputEvent::Key`) into an X11 keysym for RFB.
pub fn xt_scancode_to_x11_keysym(scancode: u32) -> Option<u32> {
    match scancode {
        0x01 => Some(0xFF1B), // Escape
        0x02 => Some(b'1' as u32),
        0x03 => Some(b'2' as u32),
        0x04 => Some(b'3' as u32),
        0x05 => Some(b'4' as u32),
        0x06 => Some(b'5' as u32),
        0x07 => Some(b'6' as u32),
        0x08 => Some(b'7' as u32),
        0x09 => Some(b'8' as u32),
        0x0A => Some(b'9' as u32),
        0x0B => Some(b'0' as u32),
        0x0C => Some(b'-' as u32),
        0x0D => Some(b'=' as u32),
        0x0E => Some(0xFF08), // BackSpace
        0x0F => Some(0xFF09), // Tab
        0x10 => Some(b'q' as u32),
        0x11 => Some(b'w' as u32),
        0x12 => Some(b'e' as u32),
        0x13 => Some(b'r' as u32),
        0x14 => Some(b't' as u32),
        0x15 => Some(b'y' as u32),
        0x16 => Some(b'u' as u32),
        0x17 => Some(b'i' as u32),
        0x18 => Some(b'o' as u32),
        0x19 => Some(b'p' as u32),
        0x1A => Some(b'[' as u32),
        0x1B => Some(b']' as u32),
        0x1C => Some(0xFF0D), // Return
        0x1D => Some(0xFFE3), // Control_L
        0x1E => Some(b'a' as u32),
        0x1F => Some(b's' as u32),
        0x20 => Some(b'd' as u32),
        0x21 => Some(b'f' as u32),
        0x22 => Some(b'g' as u32),
        0x23 => Some(b'h' as u32),
        0x24 => Some(b'j' as u32),
        0x25 => Some(b'k' as u32),
        0x26 => Some(b'l' as u32),
        0x27 => Some(b';' as u32),
        0x28 => Some(b'\'' as u32),
        0x29 => Some(b'`' as u32),
        0x2A => Some(0xFFE1), // Shift_L
        0x2B => Some(b'\\' as u32),
        0x2C => Some(b'z' as u32),
        0x2D => Some(b'x' as u32),
        0x2E => Some(b'c' as u32),
        0x2F => Some(b'v' as u32),
        0x30 => Some(b'b' as u32),
        0x31 => Some(b'n' as u32),
        0x32 => Some(b'm' as u32),
        0x33 => Some(b',' as u32),
        0x34 => Some(b'.' as u32),
        0x35 => Some(b'/' as u32),
        0x36 => Some(0xFFE2),                            // Shift_R
        0x38 => Some(0xFFE9),                            // Alt_L
        0x39 => Some(0x0020),                            // space
        0x3B..=0x44 => Some(0xFFBE + (scancode - 0x3B)), // F1..F10
        0x57 => Some(0xFFC8),                            // F11
        0x58 => Some(0xFFC9),                            // F12
        0xE047 => Some(0xFF50),                          // Home
        0xE048 => Some(0xFF52),                          // Up
        0xE049 => Some(0xFF55),                          // Page_Up
        0xE04B => Some(0xFF51),                          // Left
        0xE04D => Some(0xFF53),                          // Right
        0xE04F => Some(0xFF57),                          // End
        0xE050 => Some(0xFF54),                          // Down
        0xE051 => Some(0xFF56),                          // Page_Down
        0xE052 => Some(0xFF63),                          // Insert
        0xE053 => Some(0xFFFF),                          // Delete
        0xE05B => Some(0xFFEB),                          // Super_L (Win)
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use pipit_core::DesktopScalingMode;

    use super::*;

    #[test]
    fn vnc_rfb_encoding_and_clipboard_bridge() {
        let cfg = VncConfig {
            hostname: "127.0.0.1".to_string(),
            port: 5900,
            password: None,
            scaling_mode: DesktopScalingMode::FitToPane,
            via_ssh_jump: None,
        };
        let sess = VncSession::new(cfg, 1280, 720);
        assert!(sess.take_frame_rx().is_some());
        let ptr = sess.encode_rfb_pointer(1, 5000, -5);
        assert_eq!(ptr[0], 5);
        assert_eq!(u16::from_be_bytes([ptr[2], ptr[3]]), 1279);
        assert_eq!(u16::from_be_bytes([ptr[4], ptr[5]]), 0);

        let key = VncSession::encode_rfb_key(0xFF0D, true);
        assert_eq!(key[0], 4);
        assert_eq!(key[1], 1);

        sess.send_input(DesktopInputEvent::ClipboardText("hello-vnc".into()))
            .unwrap();
        assert_eq!(sess.last_clipboard().as_deref(), Some("hello-vnc"));
    }
}
