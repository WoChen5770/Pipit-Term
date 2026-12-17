use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use bytes::Bytes;
use pipit_core::{
    CoreError, CoreResult, TelnetConfig, TerminalSize, TerminalTransport, TransportOutput,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::runtime::Handle as TokioHandle;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const TELNET_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

const IAC: u8 = 255;
const DONT: u8 = 254;
const DO: u8 = 253;
const WONT: u8 = 252;
const WILL: u8 = 251;
const SB: u8 = 250;
const SE: u8 = 240;

const OPT_ECHO: u8 = 1;
const OPT_SGA: u8 = 3;
const OPT_TTYPE: u8 = 24;
const OPT_NAWS: u8 = 31;

/// Incremental RFC 854 Telnet IAC state machine supporting IAC escaping, SGA, ECHO, TTYPE, and NAWS.
#[derive(Debug)]
pub struct TelnetParser {
    state: State,
    sb_buf: Vec<u8>,
    terminal_type: String,
    pub naws_enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Data,
    Iac,
    Will,
    Wont,
    Do,
    Dont,
    Sb,
    SbIac,
}

impl TelnetParser {
    pub fn new(terminal_type: impl Into<String>) -> Self {
        Self {
            state: State::Data,
            sb_buf: Vec::new(),
            terminal_type: terminal_type.into(),
            naws_enabled: false,
        }
    }

    /// Feed incoming socket bytes, returning `(clean_terminal_payload, iac_replies_to_send)`.
    pub fn process(&mut self, input: &[u8], current_size: TerminalSize) -> (Vec<u8>, Vec<u8>) {
        let mut payload = Vec::with_capacity(input.len());
        let mut replies = Vec::new();

        for &b in input {
            match self.state {
                State::Data => {
                    if b == IAC {
                        self.state = State::Iac;
                    } else {
                        payload.push(b);
                    }
                }
                State::Iac => match b {
                    IAC => {
                        payload.push(IAC);
                        self.state = State::Data;
                    }
                    WILL => self.state = State::Will,
                    WONT => self.state = State::Wont,
                    DO => self.state = State::Do,
                    DONT => self.state = State::Dont,
                    SB => {
                        self.sb_buf.clear();
                        self.state = State::Sb;
                    }
                    _ => self.state = State::Data,
                },
                State::Will => {
                    match b {
                        OPT_ECHO | OPT_SGA => replies.extend_from_slice(&[IAC, DO, b]),
                        _ => replies.extend_from_slice(&[IAC, DONT, b]),
                    }
                    self.state = State::Data;
                }
                State::Wont => {
                    if matches!(b, OPT_ECHO | OPT_SGA) {
                        replies.extend_from_slice(&[IAC, DONT, b]);
                    }
                    self.state = State::Data;
                }
                State::Do => {
                    match b {
                        OPT_SGA | OPT_TTYPE => replies.extend_from_slice(&[IAC, WILL, b]),
                        OPT_NAWS => {
                            self.naws_enabled = true;
                            replies.extend_from_slice(&[IAC, WILL, OPT_NAWS]);
                            replies.extend_from_slice(&encode_naws(current_size));
                        }
                        _ => replies.extend_from_slice(&[IAC, WONT, b]),
                    }
                    self.state = State::Data;
                }
                State::Dont => {
                    if b == OPT_NAWS && self.naws_enabled {
                        self.naws_enabled = false;
                        replies.extend_from_slice(&[IAC, WONT, b]);
                    } else if matches!(b, OPT_SGA | OPT_TTYPE) {
                        replies.extend_from_slice(&[IAC, WONT, b]);
                    }
                    self.state = State::Data;
                }
                State::Sb => {
                    if b == IAC {
                        self.state = State::SbIac;
                    } else if self.sb_buf.len() < 256 {
                        self.sb_buf.push(b);
                    }
                }
                State::SbIac => {
                    if b == SE {
                        // TTYPE SEND (IAC SB 24 1 IAC SE)
                        if self.sb_buf.as_slice() == [OPT_TTYPE, 1] {
                            replies.extend_from_slice(&[IAC, SB, OPT_TTYPE, 0]);
                            replies.extend_from_slice(&escape_telnet_payload(
                                self.terminal_type.as_bytes(),
                            ));
                            replies.extend_from_slice(&[IAC, SE]);
                        }
                        self.sb_buf.clear();
                        self.state = State::Data;
                    } else if b == IAC {
                        if self.sb_buf.len() < 256 {
                            self.sb_buf.push(IAC);
                        }
                        self.state = State::Sb;
                    } else {
                        self.state = State::Data;
                    }
                }
            }
        }

        (payload, replies)
    }
}

/// Escape literal `0xFF` bytes in outbound user payload as `IAC IAC`.
pub fn escape_telnet_payload(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for &b in data {
        out.push(b);
        if b == IAC {
            out.push(IAC);
        }
    }
    out
}

/// Encode an RFC 1073 NAWS window size subnegotiation packet.
pub fn encode_naws(size: TerminalSize) -> Vec<u8> {
    let mut out = vec![IAC, SB, OPT_NAWS];
    for b in size
        .cols
        .to_be_bytes()
        .into_iter()
        .chain(size.rows.to_be_bytes())
    {
        out.push(b);
        if b == IAC {
            out.push(IAC);
        }
    }
    out.extend_from_slice(&[IAC, SE]);
    out
}

enum TelnetCmd {
    Write(Vec<u8>),
    Resize(TerminalSize),
    Close,
}

/// Pure-Rust RFC 854 Telnet transport implementing `TerminalTransport`.
pub struct TelnetTransport {
    cmd_tx: mpsc::Sender<TelnetCmd>,
    output_rx: StdMutex<Option<mpsc::Receiver<TransportOutput>>>,
    closed: Arc<AtomicBool>,
    close_signal: CancellationToken,
}

impl TelnetTransport {
    pub async fn connect(
        cfg: &TelnetConfig,
        initial_size: TerminalSize,
        tokio_handle: &TokioHandle,
    ) -> CoreResult<Self> {
        let stream = tokio::time::timeout(
            TELNET_CONNECT_TIMEOUT,
            TcpStream::connect((cfg.hostname.as_str(), cfg.port)),
        )
        .await
        .map_err(|_| {
            CoreError::Transport(format!(
                "Telnet connect {}:{} timed out",
                cfg.hostname, cfg.port
            ))
        })?
        .map_err(|e| {
            CoreError::Transport(format!("Telnet connect {}:{}: {e}", cfg.hostname, cfg.port))
        })?;

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<TelnetCmd>(256);
        let (output_tx, output_rx) = mpsc::channel::<TransportOutput>(64);
        let closed = Arc::new(AtomicBool::new(false));
        let task_closed = Arc::clone(&closed);
        let close_signal = CancellationToken::new();
        let stop_signal = close_signal.clone();
        let ttype = cfg.terminal_type.clone();

        tokio_handle.spawn(async move {
            let (mut reader, mut writer) = stream.into_split();
            let mut parser = TelnetParser::new(ttype);
            let mut cur_size = initial_size;
            let mut buf = [0_u8; 8192];

            loop {
                tokio::select! {
                    biased;
                    _ = stop_signal.cancelled() => break,
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(TelnetCmd::Write(data)) => {
                                let escaped = escape_telnet_payload(&data);
                                if writer.write_all(&escaped).await.is_err() {
                                    break;
                                }
                            }
                            Some(TelnetCmd::Resize(new_size)) => {
                                cur_size = new_size;
                                if parser.naws_enabled {
                                    let _ = writer.write_all(&encode_naws(new_size)).await;
                                }
                            }
                            Some(TelnetCmd::Close) | None => break,
                        }
                    }
                    read_res = reader.read(&mut buf) => {
                        match read_res {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let (clean, replies) = parser.process(&buf[..n], cur_size);
                                if !replies.is_empty() && writer.write_all(&replies).await.is_err() {
                                    break;
                                }
                                if !clean.is_empty() && output_tx.send(TransportOutput::Data(Bytes::from(clean))).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            task_closed.store(true, Ordering::Release);
            tokio::select! {
                _ = stop_signal.cancelled() => {}
                _ = output_tx.send(TransportOutput::Exited(None)) => {}
            }
        });

        Ok(Self {
            cmd_tx,
            output_rx: StdMutex::new(Some(output_rx)),
            closed,
            close_signal,
        })
    }
}

impl TerminalTransport for TelnetTransport {
    fn write(&self, data: &[u8]) -> CoreResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::TransportClosed);
        }
        self.cmd_tx
            .try_send(TelnetCmd::Write(data.to_vec()))
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => {
                    CoreError::Transport("Telnet input queue is full".to_string())
                }
                mpsc::error::TrySendError::Closed(_) => CoreError::TransportClosed,
            })
    }

    fn resize(&self, size: TerminalSize) -> CoreResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::TransportClosed);
        }
        self.cmd_tx
            .try_send(TelnetCmd::Resize(size))
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => {
                    CoreError::Transport("Telnet resize queue is full".to_string())
                }
                mpsc::error::TrySendError::Closed(_) => CoreError::TransportClosed,
            })
    }

    fn take_output_rx(&self) -> Option<mpsc::Receiver<TransportOutput>> {
        self.output_rx.lock().ok()?.take()
    }

    fn close(&self) -> CoreResult<()> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.close_signal.cancel();
        let _ = self.cmd_tx.try_send(TelnetCmd::Close);
        Ok(())
    }

    fn protocol_label(&self) -> &'static str {
        "Telnet"
    }
}

impl Drop for TelnetTransport {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telnet_parser_negotiates_naws_ttype_and_escapes_iac() {
        let mut parser = TelnetParser::new("xterm-256color");
        let size = TerminalSize::new(100, 32);

        // Server sends DO NAWS + SB TTYPE SEND + literal text with escaped 0xFF
        let wire = [
            IAC, DO, OPT_NAWS, IAC, SB, OPT_TTYPE, 1, IAC, SE, b'H', b'i', IAC, IAC,
        ];
        let (payload, replies) = parser.process(&wire, size);

        assert!(parser.naws_enabled);
        assert_eq!(payload, vec![b'H', b'i', 0xFF]);
        // Replies contain WILL NAWS, NAWS subnegotiation, and TTYPE IS xterm-256color
        assert!(replies.windows(3).any(|w| w == [IAC, WILL, OPT_NAWS]));
        assert!(replies.windows(14).any(|w| w == b"xterm-256color"));
        assert_eq!(
            escape_telnet_payload(&[0x41, 0xFF, 0x42]),
            vec![0x41, 0xFF, 0xFF, 0x42]
        );
    }
}
