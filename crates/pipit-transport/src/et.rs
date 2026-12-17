//! Eternal Terminal protocol 6 over TCP, bootstrapped over an authenticated SSH channel.

use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

use blake2::{
    Blake2bMac,
    digest::{Mac, consts::U32},
};
use bytes::Bytes;
use crypto_secretbox::{
    XSalsa20Poly1305,
    aead::{Aead, KeyInit},
};
use futures_util::{SinkExt, StreamExt};
use pipit_core::{CoreError, CoreResult, TerminalSize, TransportOutput};
use prost::Message;
use rand::{Rng as _, distributions::Alphanumeric};
use russh::ChannelMsg;
use subtle::ConstantTimeEq;
use tokio::net::TcpStream;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use zeroize::Zeroizing;

use crate::{RoamingTerminal, SshConnectionHandle, roaming::Io};

const VERSION: i32 = 6;
const NEW: i32 = 1;
const RETURNING: i32 = 2;
const INVALID_KEY: i32 = 3;
const RETRY: i32 = 5;
const TERMINAL_BUFFER: u8 = 1;
const TERMINAL_INFO: u8 = 2;
const INITIAL_PAYLOAD: u8 = 253;
const INITIAL_RESPONSE: u8 = 252;
const TERMINAL_CLOSE: u8 = 11;
const TERMINAL_EXIT: u8 = 12;
const KEEP_ALIVE: u8 = 0;
const FRAME_LIMIT: usize = 12 * 1024 * 1024;
const HISTORY_LIMIT: usize = 8 * 1024 * 1024;
const HEARTBEAT: Duration = Duration::from_secs(3);
const TIMEOUT: Duration = Duration::from_secs(10);
const DEAD_LINK: Duration = Duration::from_secs(15);

type Link = Framed<TcpStream, LengthDelimitedCodec>;

#[derive(Clone, PartialEq, Message)]
struct ConnectRequest {
    #[prost(string, optional, tag = "1")]
    client_id: Option<String>,
    #[prost(int32, optional, tag = "2")]
    version: Option<i32>,
    #[prost(bool, optional, tag = "4")]
    challenge: Option<bool>,
    #[prost(string, optional, tag = "5")]
    client: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ConnectResponse {
    #[prost(int32, optional, tag = "1")]
    status: Option<i32>,
    #[prost(bytes, optional, tag = "3")]
    challenge: Option<Vec<u8>>,
    #[prost(bool, optional, tag = "4")]
    reset: Option<bool>,
    #[prost(bytes, optional, tag = "5")]
    proof: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct ConnectAuth {
    #[prost(bytes, optional, tag = "1")]
    proof: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct SequenceHeader {
    #[prost(int32, optional, tag = "1")]
    sequence: Option<i32>,
    #[prost(bool, optional, tag = "2")]
    reset: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct Catchup {
    #[prost(bytes = "bytes", repeated, tag = "1")]
    frames: Vec<Bytes>,
}

#[derive(Clone, PartialEq, Message)]
struct Initial {
    #[prost(bool, optional, tag = "6")]
    exit_status: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct InitialResponse {
    #[prost(string, optional, tag = "1")]
    error: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct TerminalBuffer {
    #[prost(bytes, optional, tag = "1")]
    bytes: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct TerminalInfo {
    #[prost(int32, optional, tag = "2")]
    rows: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    cols: Option<i32>,
    #[prost(int32, optional, tag = "4")]
    width: Option<i32>,
    #[prost(int32, optional, tag = "5")]
    height: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct ExitStatus {
    #[prost(int32, optional, tag = "1")]
    code: Option<i32>,
}

/// Start a fresh ET session without putting its passkey in the remote command
/// line. The passkey and sequence history stay with the transport on reconnect.
pub async fn connect_et(
    ssh: &SshConnectionHandle,
    host: &str,
    port: u16,
    size: TerminalSize,
    runtime: &tokio::runtime::Handle,
) -> CoreResult<RoamingTerminal> {
    if host.is_empty() || port == 0 {
        return Err(CoreError::Transport("invalid ET server endpoint".into()));
    }
    let id = random_ascii(16);
    let key = Zeroizing::new(random_ascii(32));
    tokio::time::timeout(TIMEOUT, bootstrap(ssh, &id, &key))
        .await
        .map_err(|_| CoreError::Transport("ET SSH bootstrap timed out".into()))??;
    let host = host.to_owned();
    let mut client = Client::new(id, key);
    let link = tokio::time::timeout(TIMEOUT, client.initialize(&host, port))
        .await
        .map_err(|_| CoreError::Transport("ET server did not finish connecting".into()))?
        .map_err(|error| CoreError::Transport(error.to_string()))?;
    let (transport, io) = RoamingTerminal::new("ET", size);
    runtime.spawn(async move {
        client.run(link, &host, port, io).await;
    });
    Ok(transport)
}

fn random_ascii(length: usize) -> String {
    rand::rngs::OsRng
        .sample_iter(Alphanumeric)
        .take(length)
        .map(char::from)
        .collect()
}

async fn bootstrap(ssh: &SshConnectionHandle, id: &str, key: &str) -> CoreResult<()> {
    let mut channel = ssh.open_session_channel().await?;
    let run = async {
        channel
            .exec(true, "etterminal")
            .await
            .map_err(|_| et_bootstrap_error())?;
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => break,
                Some(ChannelMsg::Failure | ChannelMsg::Eof | ChannelMsg::Close) | None => {
                    return Err(et_bootstrap_error());
                }
                Some(_) => {}
            }
        }
        let input = Zeroizing::new(format!("{id}/{key}_xterm-256color\n"));
        channel
            .data(input.as_bytes())
            .await
            .map_err(|_| et_bootstrap_error())?;
        channel.eof().await.map_err(|_| et_bootstrap_error())?;
        let expected = Zeroizing::new(format!("IDPASSKEY:{id}/{key}"));
        let mut output = Zeroizing::new(Vec::new());
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Data { data } => {
                    output.extend_from_slice(&data);
                    if output.len() > 8192 {
                        break;
                    }
                    if output
                        .split(|&byte| byte == b'\n')
                        .any(|line| line.strip_suffix(b"\r").unwrap_or(line) == expected.as_bytes())
                    {
                        return Ok(());
                    }
                }
                ChannelMsg::Eof | ChannelMsg::Close => break,
                _ => {}
            }
        }
        Err(et_bootstrap_error())
    };
    let result = run.await;
    let _ = channel.close().await;
    result
}

fn et_bootstrap_error() -> CoreError {
    CoreError::Transport(
        "ET bootstrap failed. Check that etterminal and etserver are installed and running.".into(),
    )
}

struct Client {
    id: String,
    key: Zeroizing<String>,
    cipher: XSalsa20Poly1305,
    sent: u32,
    received: u32,
    backed: VecDeque<Bytes>,
    backed_bytes: usize,
    initialized: bool,
}

impl Client {
    fn new(id: String, key: Zeroizing<String>) -> Self {
        let cipher =
            XSalsa20Poly1305::new_from_slice(key.as_bytes()).expect("ET uses a 32-byte key");
        Self {
            id,
            key,
            cipher,
            sent: 0,
            received: 0,
            backed: VecDeque::new(),
            backed_bytes: 0,
            initialized: false,
        }
    }

    async fn handshake(&self, host: &str, port: u16) -> io::Result<(Link, i32)> {
        let socket = TcpStream::connect((host, port)).await?;
        socket.set_nodelay(true)?;
        let mut builder = LengthDelimitedCodec::builder();
        builder
            .length_field_length(8)
            .little_endian()
            .max_frame_length(FRAME_LIMIT);
        let mut link = builder.new_framed(socket);
        write(
            &mut link,
            ConnectRequest {
                client_id: Some(self.id.clone()),
                version: Some(VERSION),
                challenge: Some(true),
                client: Some("Pipit Term".into()),
            },
        )
        .await?;
        let mut response: ConnectResponse = read(&mut link).await?;
        if let Some(challenge) = response.challenge.take() {
            if challenge.len() != 32 {
                return Err(invalid_data("invalid ET challenge"));
            }
            let mut request = format!(
                "EternalTerminal connect auth v2\0{VERSION}\0{}\0{}\0{}\0",
                self.id.len(),
                self.id,
                challenge.len()
            )
            .into_bytes();
            request.extend(&challenge);
            request.extend(b"\x000");
            write(
                &mut link,
                ConnectAuth {
                    proof: Some(self.proof(&request)),
                },
            )
            .await?;
            response = read(&mut link).await?;
            if matches!(response.status, Some(NEW | RETURNING)) {
                let status = response.status.unwrap();
                if response.reset == Some(true) {
                    return Err(invalid_data(
                        "ET server requested an unexpected session reset",
                    ));
                }
                let mut decision = format!(
                    "EternalTerminal reset decision v3\0{VERSION}\0{}\0{}\0",
                    self.id,
                    challenge.len()
                )
                .into_bytes();
                decision.extend(&challenge);
                decision.extend(format!("\0{status}\x000\x000\0").as_bytes());
                if !response
                    .proof
                    .is_some_and(|proof| bool::from(proof.ct_eq(&self.proof(&decision))))
                {
                    return Err(invalid_data("ET server could not authenticate the session"));
                }
            }
        }
        let status = response.status.unwrap_or_default();
        match status {
            NEW | RETURNING => Ok((link, status)),
            RETRY => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "ET server is recovering",
            )),
            INVALID_KEY => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "ET session expired",
            )),
            _ => Err(invalid_data("ET server does not support protocol 6")),
        }
    }

    fn proof(&self, message: &[u8]) -> Vec<u8> {
        let mut mac =
            <Blake2bMac<U32> as Mac>::new_from_slice(self.key.as_bytes()).expect("valid ET key");
        mac.update(message);
        mac.finalize().into_bytes().to_vec()
    }

    async fn initialize(&mut self, host: &str, port: u16) -> io::Result<Link> {
        let (mut link, status) = self.handshake(host, port).await?;
        if status != NEW {
            return Err(invalid_data("ET bootstrap did not create a new session"));
        }
        self.send(
            &mut link,
            INITIAL_PAYLOAD,
            Initial {
                exit_status: Some(true),
            }
            .encode_to_vec(),
        )
        .await?;
        let (kind, data) = self.decode(&read_frame(&mut link).await?)?;
        if kind != INITIAL_RESPONSE || InitialResponse::decode(data.as_slice())?.error.is_some() {
            return Err(invalid_data("ET server rejected terminal initialization"));
        }
        self.initialized = true;
        Ok(link)
    }

    async fn recover(&mut self, host: &str, port: u16) -> io::Result<(Link, Vec<(u8, Vec<u8>)>)> {
        let (mut link, status) = self.handshake(host, port).await?;
        if status != RETURNING || !self.initialized {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "ET session is no longer available",
            ));
        }
        write(
            &mut link,
            SequenceHeader {
                sequence: i32::try_from(self.received).ok(),
                reset: None,
            },
        )
        .await?;
        let peer: SequenceHeader = read(&mut link).await?;
        let accepted = peer
            .sequence
            .and_then(|seq| u32::try_from(seq).ok())
            .filter(|&seq| seq <= self.sent && self.sent - seq <= self.backed.len() as u32)
            .ok_or_else(|| invalid_data("ET peer sequence lies outside the replay buffer"))?;
        if peer.reset == Some(true) {
            return Err(invalid_data("ET peer attempted an unrequested reset"));
        }
        let pending = (self.sent - accepted) as usize;
        let incoming: Catchup = read(&mut link).await?;
        let mut decoded = Vec::with_capacity(incoming.frames.len().min(1024));
        let mut position = self.received;
        for frame in incoming.frames {
            decoded.push(decrypt_packet(&self.cipher, position, &frame)?);
            position = increment(position)?;
        }
        write(
            &mut link,
            Catchup {
                frames: self
                    .backed
                    .iter()
                    .skip(self.backed.len() - pending)
                    .cloned()
                    .collect(),
            },
        )
        .await?;
        self.received = position;
        Ok((link, decoded))
    }

    async fn send(&mut self, link: &mut Link, kind: u8, data: Vec<u8>) -> io::Result<()> {
        let output = encrypt_packet(&self.cipher, self.sent, 0, kind, &data)?;
        self.sent = increment(self.sent)?;
        self.backed_bytes += output.len();
        self.backed.push_back(output.clone());
        while self.backed_bytes > HISTORY_LIMIT || self.backed.len() > 4096 {
            if let Some(pruned) = self.backed.pop_front() {
                self.backed_bytes -= pruned.len();
            }
        }
        link.send(output).await
    }

    fn decode(&mut self, frame: &[u8]) -> io::Result<(u8, Vec<u8>)> {
        let decoded = decrypt_packet(&self.cipher, self.received, frame)?;
        self.received = increment(self.received)?;
        Ok(decoded)
    }

    async fn send_size(&mut self, link: &mut Link, size: TerminalSize) -> io::Result<()> {
        let size = TerminalInfo {
            rows: Some(i32::from(size.rows.max(1))),
            cols: Some(i32::from(size.cols.max(1))),
            width: Some(i32::from(size.cell_width).saturating_mul(i32::from(size.cols))),
            height: Some(i32::from(size.cell_height).saturating_mul(i32::from(size.rows))),
        };
        tokio::time::timeout(
            TIMEOUT,
            self.send(link, TERMINAL_INFO, size.encode_to_vec()),
        )
        .await?
    }

    async fn run(&mut self, mut link: Link, host: &str, port: u16, mut io: Io) {
        let initial = *io.size.borrow_and_update();
        let mut live = self.send_size(&mut link, initial).await.is_ok();
        let mut last_read = Instant::now();
        let mut timer = tokio::time::interval(HEARTBEAT);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut exit = None;
        'session: loop {
            if !live {
                let recovered = tokio::select! {
                    _ = io.stop.cancelled() => break,
                    result = tokio::time::timeout(TIMEOUT, self.recover(host, port)) => result,
                };
                match recovered {
                    Ok(Ok((next, frames))) => {
                        link = next;
                        last_read = Instant::now();
                        live = true;
                        for frame in frames {
                            if let Some(code) = terminal_packet(frame, &io).await {
                                exit = code;
                                break 'session;
                            }
                        }
                    }
                    Ok(Err(error)) if error.kind() == io::ErrorKind::PermissionDenied => {
                        let _ = io.output.try_send(TransportOutput::Data(Bytes::from_static(
                            b"\r\nEternal Terminal session expired.\r\n",
                        )));
                        break;
                    }
                    _ => {
                        tokio::select! {
                            _ = io.stop.cancelled() => break,
                            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        }
                        continue;
                    }
                }
            }
            tokio::select! {
                _ = io.stop.cancelled() => break,
                data = io.input.recv() => {
                    let Some(data) = data else { break };
                    let data = TerminalBuffer { bytes: Some(data) }.encode_to_vec();
                    live = tokio::time::timeout(TIMEOUT, self.send(&mut link, TERMINAL_BUFFER, data))
                        .await.is_ok_and(|result| result.is_ok());
                }
                changed = io.size.changed() => {
                    if changed.is_err() { break; }
                    let size = *io.size.borrow_and_update();
                    live = self.send_size(&mut link, size).await.is_ok();
                }
                data = read_frame(&mut link) => {
                    match data.and_then(|frame| self.decode(&frame)) {
                        Ok(frame) => {
                            last_read = Instant::now();
                            if let Some(code) = terminal_packet(frame, &io).await {
                                exit = code;
                                break;
                            }
                        }
                        Err(_) => live = false,
                    }
                }
                _ = timer.tick() => {
                    live = last_read.elapsed() < DEAD_LINK
                        && tokio::time::timeout(TIMEOUT, self.send(&mut link, KEEP_ALIVE, Vec::new()))
                            .await.is_ok_and(|result| result.is_ok());
                }
            }
        }
        let _ = io.output.try_send(TransportOutput::Exited(exit));
        io.stop.cancel();
    }
}

fn nonce(sequence: u32, direction: u8) -> [u8; 24] {
    let mut nonce = [0; 24];
    // Protocol 6 increments the counter before encrypting the first packet.
    nonce[..4].copy_from_slice(&(sequence + 1).to_le_bytes());
    nonce[23] = direction;
    nonce
}

fn increment(sequence: u32) -> io::Result<u32> {
    if sequence >= i32::MAX as u32 {
        Err(invalid_data("ET sequence space exhausted"))
    } else {
        Ok(sequence + 1)
    }
}

fn encrypt_packet(
    cipher: &XSalsa20Poly1305,
    sequence: u32,
    direction: u8,
    kind: u8,
    data: &[u8],
) -> io::Result<Bytes> {
    let protected = cipher
        .encrypt(&nonce(sequence, direction).into(), data)
        .map_err(|_| invalid_data("ET encryption failed"))?;
    let mut packet = Vec::with_capacity(protected.len() + 2);
    packet.extend([1, kind]);
    packet.extend(protected);
    Ok(packet.into())
}

fn decrypt_packet(
    cipher: &XSalsa20Poly1305,
    sequence: u32,
    data: &[u8],
) -> io::Result<(u8, Vec<u8>)> {
    let [1, kind, payload @ ..] = data else {
        return Err(invalid_data("invalid ET encrypted frame"));
    };
    cipher
        .decrypt(&nonce(sequence, 1).into(), payload)
        .map(|bytes| (*kind, bytes))
        .map_err(|_| invalid_data("could not authenticate ET frame"))
}

async fn terminal_packet((kind, data): (u8, Vec<u8>), io: &Io) -> Option<Option<i32>> {
    match kind {
        TERMINAL_BUFFER => {
            if let Ok(TerminalBuffer { bytes: Some(data) }) =
                TerminalBuffer::decode(data.as_slice())
            {
                tokio::select! {
                    _ = io.stop.cancelled() => return Some(None),
                    sent = io.output.send(TransportOutput::Data(data.into())) => {
                        if sent.is_err() { return Some(None); }
                    }
                }
            }
        }
        TERMINAL_CLOSE => return Some(None),
        TERMINAL_EXIT => {
            return Some(
                ExitStatus::decode(data.as_slice())
                    .ok()
                    .and_then(|exit| exit.code),
            );
        }
        _ => {}
    }
    None
}

async fn write(link: &mut Link, value: impl Message) -> io::Result<()> {
    link.send(Bytes::from(value.encode_to_vec())).await
}

async fn read<T: Message + Default>(link: &mut Link) -> io::Result<T> {
    T::decode(read_frame(link).await?.as_ref()).map_err(Into::into)
}

async fn read_frame(link: &mut Link) -> io::Result<Bytes> {
    link.next()
        .await
        .transpose()?
        .map(|frame| frame.freeze())
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "ET socket closed"))
}

fn invalid_data(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_frames_use_direction_and_sequence_and_reject_tampering() {
        let client = Client::new("test".into(), Zeroizing::new("k".repeat(32)));
        let packet = encrypt_packet(&client.cipher, 11, 1, TERMINAL_BUFFER, b"output").unwrap();
        assert_eq!(
            decrypt_packet(&client.cipher, 11, &packet).unwrap(),
            (TERMINAL_BUFFER, b"output".to_vec())
        );
        assert!(decrypt_packet(&client.cipher, 12, &packet).is_err());
        let mut tampered = packet.to_vec();
        tampered[3] ^= 0xff;
        assert!(decrypt_packet(&client.cipher, 11, &tampered).is_err());
    }
}

#[cfg(test)]
mod resume_test {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn returning_session_replays_only_unacknowledged_encrypted_frames() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let key = "k".repeat(32);
        let mut client = Client::new("fixture".into(), Zeroizing::new(key.clone()));
        let cipher = XSalsa20Poly1305::new_from_slice(key.as_bytes()).unwrap();
        let prior = encrypt_packet(&cipher, 0, 0, TERMINAL_BUFFER, b"already received").unwrap();
        let missing = encrypt_packet(&cipher, 1, 0, TERMINAL_BUFFER, b"replayed input").unwrap();
        client.initialized = true;
        client.sent = 2;
        client.received = 1;
        client.backed.extend([prior, missing.clone()]);
        let fixture = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut builder = LengthDelimitedCodec::builder();
            builder.length_field_length(8).little_endian();
            let mut stream = builder.new_framed(socket);
            let request: ConnectRequest = read(&mut stream).await.unwrap();
            assert_eq!(request.client_id.as_deref(), Some("fixture"));
            write(
                &mut stream,
                ConnectResponse {
                    status: Some(RETURNING),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let received: SequenceHeader = read(&mut stream).await.unwrap();
            assert_eq!(received.sequence, Some(1));
            write(
                &mut stream,
                SequenceHeader {
                    sequence: Some(1),
                    reset: None,
                },
            )
            .await
            .unwrap();
            let bytes = encrypt_packet(&cipher, 1, 1, TERMINAL_BUFFER, b"restored output").unwrap();
            write(
                &mut stream,
                Catchup {
                    frames: vec![bytes],
                },
            )
            .await
            .unwrap();
            let replayed: Catchup = read(&mut stream).await.unwrap();
            assert_eq!(replayed.frames, [missing]);
        });
        let (_, output) = tokio::time::timeout(TIMEOUT, client.recover("127.0.0.1", port))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(output, [(TERMINAL_BUFFER, b"restored output".to_vec())]);
        assert_eq!(client.received, 2);
        fixture.await.unwrap();
    }
}
