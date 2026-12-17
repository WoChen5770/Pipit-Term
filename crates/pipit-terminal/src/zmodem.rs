use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use pipit_core::{TerminalTransport, TransportOutput};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

const ZDLE: u8 = 0x18;
const HEX_PREFIX: &[u8] = b"**\x18B";
const HEX_DATA: usize = 14;
const CAN: &[u8] = b"\x18\x18\x18\x18\x18\x18\x18\x18\x08\x08\x08\x08\x08\x08\x08\x08";
const READY_TIMEOUT: Duration = Duration::from_secs(45);
#[cfg(not(test))]
const PACKET_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(test)]
const PACKET_TIMEOUT: Duration = Duration::from_millis(500);
const DATA_CHUNK: usize = 8192;
const MAX_PACKET: usize = 64 * 1024;

const ZRQINIT: u8 = 0;
const ZRINIT: u8 = 1;
const ZSINIT: u8 = 2;
const ZACK: u8 = 3;
const ZFILE: u8 = 4;
const ZSKIP: u8 = 5;
const ZABORT: u8 = 7;
const ZFIN: u8 = 8;
const ZRPOS: u8 = 9;
const ZDATA: u8 = 10;
const ZEOF: u8 = 11;
const ZFERR: u8 = 12;
const ZCHALLENGE: u8 = 14;
const ZCAN: u8 = 16;
const ZCRCE: u8 = b'h';
const ZCRCG: u8 = b'i';
const ZCRCQ: u8 = b'j';
const ZCRCW: u8 = b'k';
const CANFC32: u8 = 0x20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Send,
    Receive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamProtocol {
    Zmodem,
    Trzsz,
    Xmodem,
    Ymodem,
}

impl StreamProtocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::Zmodem => "Zmodem",
            Self::Trzsz => "Trzsz",
            Self::Xmodem => "Xmodem",
            Self::Ymodem => "Ymodem",
        }
    }
}

pub enum Selection {
    Send(Vec<PathBuf>),
    Receive(PathBuf),
}

pub struct Offer {
    pub protocol: StreamProtocol,
    pub direction: Direction,
    pub bytes: Arc<AtomicU64>,
    pub total: Arc<AtomicU64>,
    pub cancel: CancellationToken,
    pub choose: oneshot::Sender<Selection>,
    pub result: oneshot::Receiver<Result<(), Error>>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Transfer cancelled")]
    Cancelled,
    #[error("Transfer timed out")]
    Timeout,
    #[error("Terminal link ended")]
    Ended,
    #[error("File transfer checksum mismatch")]
    Checksum,
    #[error("Invalid terminal transfer: {0}")]
    Protocol(&'static str),
    #[error("File transfer error: {0}")]
    File(#[from] io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Checksum {
    Crc16,
    Crc32,
}

impl Checksum {
    fn len(self) -> usize {
        match self {
            Self::Crc16 => 2,
            Self::Crc32 => 4,
        }
    }

    fn calculate(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Crc16 => crc16(data).to_be_bytes().to_vec(),
            Self::Crc32 => crc32fast::hash(data).to_le_bytes().to_vec(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Header {
    kind: u8,
    fields: [u8; 4],
    checksum: Checksum,
}

impl Header {
    fn position(self) -> u32 {
        u32::from_le_bytes(self.fields)
    }

    fn body(self) -> [u8; 5] {
        [
            self.kind,
            self.fields[0],
            self.fields[1],
            self.fields[2],
            self.fields[3],
        ]
    }

    fn from_bytes(bytes: &[u8], checksum: Checksum) -> Result<Self, Error> {
        if checksum.calculate(&bytes[..5]) != bytes[5..] {
            return Err(Error::Checksum);
        }
        Ok(Self {
            kind: bytes[0],
            fields: bytes[1..5].try_into().expect("four header fields"),
            checksum,
        })
    }

    fn hex(kind: u8, position: u32) -> Vec<u8> {
        let header = Self {
            kind,
            fields: position.to_le_bytes(),
            checksum: Checksum::Crc16,
        };
        let mut encoded = HEX_PREFIX.to_vec();
        for byte in header
            .body()
            .into_iter()
            .chain(crc16(&header.body()).to_be_bytes())
        {
            const HEX: &[u8] = b"0123456789abcdef";
            encoded.push(HEX[usize::from(byte >> 4)]);
            encoded.push(HEX[usize::from(byte & 15)]);
        }
        encoded.extend_from_slice(b"\r\n");
        if !matches!(kind, ZACK | ZFIN) {
            encoded.push(0x11);
        }
        encoded
    }
}

pub(crate) fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &byte in bytes {
        crc ^= (byte as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn hex_decode(octets: &[u8; HEX_DATA]) -> Result<Header, Error> {
    let mut bytes = [0; 7];
    for (index, destination) in bytes.iter_mut().enumerate() {
        let hex = |byte: u8| {
            (byte as char)
                .to_digit(16)
                .map(|byte| byte as u8)
                .ok_or(Error::Protocol("invalid hex header"))
        };
        *destination = hex(octets[2 * index])? << 4 | hex(octets[2 * index + 1])?;
    }
    Header::from_bytes(&bytes, Checksum::Crc16)
}

/// Retains only a fragmented start header. Plain terminal output stays on the fast path.
#[derive(Default)]
pub(crate) struct Detector {
    partial: Vec<u8>,
    started: Option<Instant>,
}

pub(crate) struct Start {
    initial: Header,
    rest: Bytes,
}

impl Detector {
    pub(crate) fn scan(&mut self, chunk: Bytes) -> (Bytes, Option<Start>) {
        let chunk = if self.partial.is_empty() {
            chunk
        } else {
            let mut joined = std::mem::take(&mut self.partial);
            joined.extend_from_slice(&chunk);
            Bytes::from(joined)
        };
        for (offset, prefix) in chunk.windows(HEX_PREFIX.len()).enumerate() {
            if prefix != HEX_PREFIX {
                continue;
            }
            let first = offset + HEX_PREFIX.len();
            let last = first + HEX_DATA;
            if last > chunk.len() {
                self.partial.extend_from_slice(&chunk[offset..]);
                self.started = Some(Instant::now());
                return (chunk.slice(..offset), None);
            }
            let octets = chunk[first..last].try_into().expect("hex header length");
            if let Ok(initial) = hex_decode(octets)
                && matches!(initial.kind, ZRQINIT | ZRINIT)
            {
                return (
                    chunk.slice(..offset),
                    Some(Start {
                        initial,
                        rest: chunk.slice(last..),
                    }),
                );
            }
        }
        let suffix = (1..HEX_PREFIX.len())
            .rev()
            .find(|&size| chunk.ends_with(&HEX_PREFIX[..size]))
            .unwrap_or(0);
        let plain = chunk.len() - suffix;
        self.partial.extend_from_slice(&chunk[plain..]);
        self.started = (suffix > 0).then(Instant::now);
        (chunk.slice(..plain), None)
    }

    pub(crate) fn flush(&mut self) -> Vec<u8> {
        self.started = None;
        std::mem::take(&mut self.partial)
    }

    pub(crate) fn flush_if_idle(&mut self) -> Option<Vec<u8>> {
        if self
            .started
            .is_some_and(|started| started.elapsed() >= Duration::from_millis(300))
        {
            return Some(self.flush());
        }
        None
    }
}

pub(crate) async fn run(
    start: Start,
    output: &mut mpsc::Receiver<TransportOutput>,
    transport: &dyn TerminalTransport,
    offers: &mpsc::Sender<Offer>,
) -> (Bytes, Option<TransportOutput>) {
    let direction = if start.initial.kind == ZRINIT {
        Direction::Send
    } else {
        Direction::Receive
    };
    let (offer, pending) = pending_offer(StreamProtocol::Zmodem, direction);
    let bytes = offer.bytes.clone();
    let total = offer.total.clone();
    let cancel = offer.cancel.clone();
    let mut wire = Wire::new(transport, output, start.rest.as_ref());
    let outcome = if offers.try_send(offer).is_ok() {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            value = async {
                let choice = pending.selection.await?;
                match (direction, choice) {
                    (Direction::Receive, Selection::Receive(directory)) => wire.receive(&directory, &bytes, &total).await,
                    (Direction::Send, Selection::Send(paths)) => wire.transmit(start.initial, &paths, &bytes, &total).await,
                    _ => Err(Error::Cancelled),
                }
            } => value,
        }
    } else {
        Err(Error::Cancelled)
    };
    if outcome.is_err() {
        let _ = tokio::time::timeout(Duration::from_millis(500), transport.write_stream(CAN)).await;
        wire.buffered.clear();
    }
    let _ = pending.done.send(outcome);
    wire.finish()
}

pub(crate) struct PendingOffer {
    pub selection: std::pin::Pin<Box<dyn Future<Output = Result<Selection, Error>> + Send>>,
    pub done: oneshot::Sender<Result<(), Error>>,
}

pub(crate) fn pending_offer(
    protocol: StreamProtocol,
    direction: Direction,
) -> (Offer, PendingOffer) {
    let (choose, selection) = oneshot::channel();
    let (done, result) = oneshot::channel();
    (
        Offer {
            protocol,
            direction,
            choose,
            result,
            bytes: Arc::new(AtomicU64::new(0)),
            total: Arc::new(AtomicU64::new(0)),
            cancel: CancellationToken::new(),
        },
        PendingOffer {
            selection: Box::pin(async move {
                tokio::time::timeout(READY_TIMEOUT, selection)
                    .await
                    .map_err(|_| Error::Timeout)?
                    .map_err(|_| Error::Cancelled)
            }),
            done,
        },
    )
}

pub(crate) struct Wire<'a> {
    transport: &'a dyn TerminalTransport,
    output: &'a mut mpsc::Receiver<TransportOutput>,
    buffered: VecDeque<u8>,
    exited: Option<TransportOutput>,
}

impl<'a> Wire<'a> {
    pub fn new(
        transport: &'a dyn TerminalTransport,
        output: &'a mut mpsc::Receiver<TransportOutput>,
        rest: &[u8],
    ) -> Self {
        Self {
            transport,
            output,
            buffered: rest.iter().copied().collect(),
            exited: None,
        }
    }

    pub fn finish(self) -> (Bytes, Option<TransportOutput>) {
        (Bytes::from(Vec::from(self.buffered)), self.exited)
    }

    pub fn clear_buffered(&mut self) {
        self.buffered.clear();
    }

    pub async fn put(&self, bytes: &[u8]) -> Result<(), Error> {
        tokio::time::timeout(PACKET_TIMEOUT, self.transport.write_stream(bytes))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Ended)
    }

    async fn send_header(&self, kind: u8, position: u32) -> Result<(), Error> {
        self.put(&Header::hex(kind, position)).await
    }

    pub async fn next(&mut self) -> Result<u8, Error> {
        while self.buffered.is_empty() {
            match self.output.recv().await {
                Some(TransportOutput::Data(bytes)) => self.buffered.extend(bytes.iter().copied()),
                stop => {
                    self.exited = Some(stop.unwrap_or(TransportOutput::Exited(None)));
                    return Err(Error::Ended);
                }
            }
        }
        Ok(self.buffered.pop_front().expect("received byte"))
    }

    async fn byte(&mut self) -> Result<u8, Error> {
        loop {
            let byte = self.next().await?;
            if !matches!(byte, 0x11 | 0x13 | 0x91 | 0x93) {
                return Ok(byte);
            }
        }
    }

    async fn quoted(&mut self) -> Result<Quoted, Error> {
        let value = self.byte().await?;
        if value != ZDLE {
            return Ok(Quoted::Data(value));
        }
        match self.byte().await? {
            value if matches!(value, ZCRCE | ZCRCG | ZCRCQ | ZCRCW) => Ok(Quoted::End(value)),
            ZDLE => Err(Error::Cancelled),
            b'l' => Ok(Quoted::Data(0x7f)),
            b'm' => Ok(Quoted::Data(0xff)),
            value if value & 0x60 == 0x40 => Ok(Quoted::Data(value ^ 0x40)),
            _ => Err(Error::Protocol("invalid escape")),
        }
    }

    async fn data_byte(&mut self) -> Result<u8, Error> {
        match self.quoted().await? {
            Quoted::Data(byte) => Ok(byte),
            Quoted::End(_) => Err(Error::Protocol("unexpected packet terminator")),
        }
    }

    async fn header(&mut self) -> Result<Header, Error> {
        tokio::time::timeout(PACKET_TIMEOUT, self.read_header())
            .await
            .map_err(|_| Error::Timeout)?
    }

    async fn read_header(&mut self) -> Result<Header, Error> {
        let mut pad = false;
        let mut cancel = 0;
        let encoding = loop {
            let byte = self.byte().await?;
            if byte == ZDLE {
                cancel += 1;
                if cancel >= 5 {
                    return Err(Error::Cancelled);
                }
            } else {
                cancel = 0;
            }
            if pad && byte == ZDLE {
                let encoding = self.byte().await?;
                if matches!(encoding, b'A' | b'B' | b'C') {
                    break encoding;
                }
                pad = encoding == b'*';
            } else {
                pad = byte == b'*';
            }
        };
        let header = if encoding == b'B' {
            let mut ascii = [0; HEX_DATA];
            for value in &mut ascii {
                *value = self.byte().await?;
            }
            let header = hex_decode(&ascii)?;
            if self.byte().await? & 0x7f != b'\r' || self.byte().await? & 0x7f != b'\n' {
                return Err(Error::Protocol("invalid hex trailer"));
            }
            header
        } else {
            let checksum = if encoding == b'C' {
                Checksum::Crc32
            } else {
                Checksum::Crc16
            };
            let mut bytes = [0; 9];
            let len = 5 + checksum.len();
            for slot in &mut bytes[..len] {
                *slot = self.data_byte().await?;
            }
            Header::from_bytes(&bytes[..len], checksum)?
        };
        if matches!(header.kind, ZABORT | ZCAN | ZFERR) {
            return Err(Error::Cancelled);
        }
        Ok(header)
    }

    async fn subpacket(&mut self, checksum: Checksum) -> Result<(Vec<u8>, u8), Error> {
        tokio::time::timeout(PACKET_TIMEOUT, self.read_subpacket(checksum))
            .await
            .map_err(|_| Error::Timeout)?
    }

    async fn read_subpacket(&mut self, checksum: Checksum) -> Result<(Vec<u8>, u8), Error> {
        let mut bytes = Vec::with_capacity(DATA_CHUNK + 1);
        let marker = loop {
            match self.quoted().await? {
                Quoted::Data(byte) if bytes.len() < MAX_PACKET => bytes.push(byte),
                Quoted::Data(_) => return Err(Error::Protocol("data packet too large")),
                Quoted::End(marker) => break marker,
            }
        };
        bytes.push(marker);
        let expected = checksum.calculate(&bytes);
        for byte in expected {
            if self.data_byte().await? != byte {
                return Err(Error::Checksum);
            }
        }
        bytes.pop();
        Ok((bytes, marker))
    }

    async fn receive(
        &mut self,
        root: &Path,
        bytes: &AtomicU64,
        total: &AtomicU64,
    ) -> Result<(), Error> {
        let flags = 0x01 | 0x02 | CANFC32;
        self.send_header(ZRINIT, u32::from(flags as u8) << 24)
            .await?;
        loop {
            let header = self.header().await?;
            match header.kind {
                ZRQINIT => {
                    self.send_header(ZRINIT, u32::from(flags as u8) << 24)
                        .await?
                }
                ZSINIT => {
                    self.subpacket(header.checksum).await?;
                    self.send_header(ZACK, 0).await?;
                }
                ZCHALLENGE => self.send_header(ZACK, header.position()).await?,
                ZFILE => {
                    let (meta, _) = self.subpacket(header.checksum).await?;
                    let (name, size) = file_offer(&meta)?;
                    total.fetch_add(size.unwrap_or(0), Ordering::Relaxed);
                    self.receive_file(root, name, size, bytes).await?;
                    self.send_header(ZRINIT, u32::from(flags as u8) << 24)
                        .await?;
                }
                ZFIN => {
                    self.send_header(ZFIN, 0).await?;
                    return tokio::time::timeout(PACKET_TIMEOUT, async {
                        if self.byte().await? != b'O' || self.byte().await? != b'O' {
                            return Err(Error::Protocol("invalid finish acknowledgement"));
                        }
                        Ok(())
                    })
                    .await
                    .map_err(|_| Error::Timeout)?;
                }
                _ => return Err(Error::Protocol("unexpected receive header")),
            }
        }
    }

    async fn receive_file(
        &mut self,
        root: &Path,
        name: &str,
        size: Option<u64>,
        bytes: &AtomicU64,
    ) -> Result<(), Error> {
        let (file, part) = tempfile::Builder::new()
            .prefix(".pipit-zmodem-")
            .tempfile_in(root)?
            .into_parts();
        let mut local = tokio::fs::File::from_std(file);
        self.send_header(ZRPOS, 0).await?;
        let mut position = 0u32;
        loop {
            let frame = self.header().await?;
            if frame.position() != position {
                return Err(Error::Protocol("unexpected file offset"));
            }
            if frame.kind == ZEOF {
                if size.is_some_and(|size| size != u64::from(position)) {
                    return Err(Error::Protocol("received file length differs from offer"));
                }
                local.flush().await?;
                local.sync_all().await?;
                drop(local);
                publish(part, root, name)?;
                return Ok(());
            }
            if frame.kind != ZDATA {
                return Err(Error::Protocol("expected file data"));
            }
            loop {
                let (chunk, marker) = self.subpacket(frame.checksum).await?;
                position = position
                    .checked_add(chunk.len() as u32)
                    .ok_or(Error::Protocol("file exceeds protocol limit"))?;
                if size.is_some_and(|size| size < u64::from(position)) {
                    return Err(Error::Protocol("received more bytes than announced"));
                }
                local.write_all(&chunk).await?;
                bytes.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                if matches!(marker, ZCRCQ | ZCRCW) {
                    self.send_header(ZACK, position).await?;
                }
                if matches!(marker, ZCRCE | ZCRCW) {
                    break;
                }
            }
        }
    }

    async fn transmit(
        &mut self,
        mut ready: Header,
        paths: &[PathBuf],
        bytes: &AtomicU64,
        total: &AtomicU64,
    ) -> Result<(), Error> {
        if paths.is_empty() {
            return Err(Error::Cancelled);
        }
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| valid_filename(name))
                .ok_or(Error::Protocol("invalid local file name"))?;
            let metadata = tokio::fs::metadata(path).await?;
            if !metadata.is_file() || metadata.len() > u32::MAX as u64 {
                return Err(Error::Protocol(
                    "Zmodem requires a regular file below 4 GiB",
                ));
            }
            total.fetch_add(metadata.len(), Ordering::Relaxed);
            files.push((path, name, metadata.len()));
        }
        for (path, name, size) in files {
            let checksum = if ready.fields[3] & CANFC32 != 0 {
                Checksum::Crc32
            } else {
                Checksum::Crc16
            };
            let meta = format!("{name}\0{size} 0 0 0\0");
            self.put(&binary_header(ZFILE, 0x0100_0000, checksum))
                .await?;
            self.put(&packet(meta.as_bytes(), ZCRCW, checksum)).await?;
            let response = self.header().await?;
            if response.kind == ZSKIP {
                continue;
            }
            if response.kind != ZRPOS || response.position() != 0 {
                return Err(Error::Protocol(
                    "receiver did not accept the file at offset zero",
                ));
            }
            let mut file = tokio::fs::File::open(path).await?;
            let reported_limit =
                usize::from(u16::from_le_bytes([ready.fields[0], ready.fields[1]]));
            let chunk_size = if reported_limit == 0 {
                DATA_CHUNK
            } else {
                DATA_CHUNK.min(reported_limit)
            };
            let mut buffer = vec![0; chunk_size];
            let mut position = 0u32;
            self.put(&binary_header(ZDATA, 0, checksum)).await?;
            loop {
                let read = file.read(&mut buffer).await?;
                if read == 0 {
                    if u64::from(position) != size {
                        return Err(Error::Protocol("local file changed during transfer"));
                    }
                    self.put(&packet(&[], ZCRCE, checksum)).await?;
                    break;
                }
                position = position
                    .checked_add(read as u32)
                    .ok_or(Error::Protocol("file exceeds protocol limit"))?;
                if u64::from(position) > size {
                    return Err(Error::Protocol("local file changed during transfer"));
                }
                self.put(&packet(&buffer[..read], ZCRCQ, checksum)).await?;
                let response = self.header().await?;
                if response.kind != ZACK || response.position() != position {
                    return Err(Error::Protocol("receiver did not acknowledge file data"));
                }
                bytes.fetch_add(read as u64, Ordering::Relaxed);
            }
            self.put(&binary_header(ZEOF, position, checksum)).await?;
            ready = self.header().await?;
            if ready.kind != ZRINIT {
                return Err(Error::Protocol("receiver did not finish the file"));
            }
        }
        self.send_header(ZFIN, 0).await?;
        if self.header().await?.kind != ZFIN {
            return Err(Error::Protocol("receiver did not close the transfer"));
        }
        self.put(b"OO").await
    }
}

enum Quoted {
    Data(u8),
    End(u8),
}

fn escape(output: &mut Vec<u8>, bytes: impl IntoIterator<Item = u8>) {
    for byte in bytes {
        match byte {
            0x7f => output.extend_from_slice(&[ZDLE, b'l']),
            0xff => output.extend_from_slice(&[ZDLE, b'm']),
            value if value & 0x60 == 0 => output.extend_from_slice(&[ZDLE, value ^ 0x40]),
            value => output.push(value),
        }
    }
}

fn binary_header(kind: u8, position: u32, checksum: Checksum) -> Vec<u8> {
    let header = Header {
        kind,
        fields: position.to_le_bytes(),
        checksum,
    };
    let prefix = if checksum == Checksum::Crc32 {
        b'C'
    } else {
        b'A'
    };
    let mut encoded = vec![b'*', ZDLE, prefix];
    let body = header.body();
    escape(
        &mut encoded,
        body.into_iter().chain(checksum.calculate(&body)),
    );
    encoded
}

fn packet(bytes: &[u8], marker: u8, checksum: Checksum) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(bytes.len() + 6);
    escape(&mut encoded, bytes.iter().copied());
    encoded.extend_from_slice(&[ZDLE, marker]);
    let mut data = Vec::with_capacity(bytes.len() + 1);
    data.extend_from_slice(bytes);
    data.push(marker);
    escape(&mut encoded, checksum.calculate(&data));
    if marker == ZCRCW {
        encoded.push(0x11);
    }
    encoded
}

fn file_offer(bytes: &[u8]) -> Result<(&str, Option<u64>), Error> {
    let meta = std::str::from_utf8(bytes).map_err(|_| Error::Protocol("filename must be UTF-8"))?;
    let (name, fields) = meta
        .split_once('\0')
        .ok_or(Error::Protocol("missing filename delimiter"))?;
    if !valid_filename(name) {
        return Err(Error::Protocol(
            "filename must be a single safe path component",
        ));
    }
    let size = fields
        .trim_end_matches('\0')
        .split_ascii_whitespace()
        .next()
        .map(|value| {
            value
                .parse::<u64>()
                .map_err(|_| Error::Protocol("invalid file length"))
        })
        .transpose()?;
    if size.is_some_and(|size| size > u32::MAX as u64) {
        return Err(Error::Protocol("file exceeds protocol limit"));
    }
    Ok((name, size))
}

pub(crate) fn valid_filename(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 240
        || matches!(name, "." | "..")
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name);
    let is_windows_reserved = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    !is_windows_reserved
}

pub(crate) fn publish(mut part: tempfile::TempPath, root: &Path, name: &str) -> Result<(), Error> {
    let mut target = root.join(name);
    let path = Path::new(name);
    for index in 0..1000 {
        if index != 0 {
            let stem = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or(name);
            let mut alternative = format!("{stem} ({index})");
            if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
                alternative.push('.');
                alternative.push_str(extension);
            }
            target = root.join(alternative);
        }
        match part.persist_noclobber(&target) {
            Ok(()) => return Ok(()),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => part = error.path,
            Err(error) => return Err(Error::File(error.error)),
        }
    }
    Err(Error::Protocol("no available filename"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pipit_core::{CoreError, CoreResult, TerminalSize};

    pub(crate) struct Peer(pub(crate) mpsc::Sender<TransportOutput>);

    impl TerminalTransport for Peer {
        fn write(&self, bytes: &[u8]) -> CoreResult<()> {
            self.0
                .try_send(TransportOutput::Data(Bytes::copy_from_slice(bytes)))
                .map_err(|_| CoreError::TransportClosed)
        }
        fn resize(&self, _: TerminalSize) -> CoreResult<()> {
            Ok(())
        }
        fn take_output_rx(&self) -> Option<mpsc::Receiver<TransportOutput>> {
            None
        }
        fn close(&self) -> CoreResult<()> {
            Ok(())
        }
        fn protocol_label(&self) -> &'static str {
            "Fixture"
        }
    }

    #[test]
    fn real_start_header_can_be_fragmented_without_consuming_the_shell_text() {
        let mut scanner = Detector::default();
        let initial = b"**\x18B00000000000000\r\n";
        let (prefix, start) = scanner.scan(Bytes::from_static(b"remote: **\x18"));
        assert_eq!(prefix, "remote: ");
        assert!(start.is_none());
        let (prefix, start) = scanner.scan(Bytes::copy_from_slice(&initial[3..]));
        assert!(prefix.is_empty());
        assert_eq!(start.unwrap().initial.kind, ZRQINIT);
        assert_eq!(crc16(b"123456789"), 0x31c3);
        assert!(file_offer(b"../secrets\0" as &[u8]).is_err());
        assert!(file_offer(b"C:\\secrets\0" as &[u8]).is_err());
    }

    #[tokio::test]
    async fn peers_transfer_binary_files_and_preserve_existing_names() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let path = source.path().join("report.bin");
        let contents: Vec<u8> = (0..20_000).map(|byte| byte as u8).collect();
        std::fs::write(&path, &contents).unwrap();
        std::fs::write(target.path().join("report.bin"), b"existing").unwrap();

        let (to_sender, mut sender_in) = mpsc::channel(64);
        let (to_receiver, mut receiver_in) = mpsc::channel(64);
        let from_receiver = Peer(to_sender);
        let from_sender = Peer(to_receiver);
        let sent = AtomicU64::new(0);
        let send_total = AtomicU64::new(0);
        let received = AtomicU64::new(0);
        let receive_total = AtomicU64::new(0);
        let sender = async {
            let mut wire = Wire {
                transport: &from_sender,
                output: &mut sender_in,
                buffered: VecDeque::new(),
                exited: None,
            };
            let header = wire.header().await?;
            wire.transmit(header, &[path], &sent, &send_total).await
        };
        let receiver = async {
            let mut wire = Wire {
                transport: &from_receiver,
                output: &mut receiver_in,
                buffered: VecDeque::new(),
                exited: None,
            };
            wire.receive(target.path(), &received, &receive_total).await
        };
        let (upload, download) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(sender, receiver)
        })
        .await
        .unwrap();
        upload.unwrap();
        download.unwrap();
        assert_eq!(received.load(Ordering::Relaxed), contents.len() as u64);
        assert_eq!(sent.load(Ordering::Relaxed), contents.len() as u64);
        assert_eq!(
            std::fs::read(target.path().join("report.bin")).unwrap(),
            b"existing"
        );
        assert_eq!(
            std::fs::read(target.path().join("report (1).bin")).unwrap(),
            contents
        );
        assert_eq!(std::fs::read_dir(target.path()).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn checksum_error_sends_can_and_releases_the_terminal_stream() {
        let folder = tempfile::tempdir().unwrap();
        let (incoming, mut output) = mpsc::channel(32);
        let (outgoing, mut writes) = mpsc::channel(32);
        let (offers, mut prompts) = mpsc::channel::<Offer>(1);
        let transport = Peer(outgoing);
        let mut detector = Detector::default();
        let (_, start) = detector.scan(Bytes::from(Header::hex(ZRQINIT, 0)));
        let checksum = Checksum::Crc32;
        let simulate = async {
            let offer = prompts.recv().await.unwrap();
            offer
                .choose
                .send(Selection::Receive(folder.path().to_owned()))
                .ok()
                .unwrap();
            let mut payload = binary_header(ZFILE, 0, checksum);
            payload.extend(packet(b"sample.txt\0\x35 0 0\0", ZCRCW, checksum));
            payload.extend(binary_header(ZDATA, 0, checksum));
            let mut corrupt = packet(b"hello", ZCRCE, checksum);
            corrupt[0] = b'H';
            payload.extend(corrupt);
            incoming
                .send(TransportOutput::Data(Bytes::from(payload)))
                .await
                .unwrap();
            assert!(matches!(offer.result.await.unwrap(), Err(Error::Checksum)));
            while let Some(TransportOutput::Data(bytes)) = writes.recv().await {
                if bytes.as_ref() == CAN {
                    break;
                }
            }
            incoming
                .send(TransportOutput::Data(Bytes::from_static(b"$ normal shell")))
                .await
                .unwrap();
        };
        let ((rest, ended), ()) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(
                run(start.unwrap(), &mut output, &transport, &offers),
                simulate
            )
        })
        .await
        .unwrap();
        assert!(rest.is_empty() && ended.is_none());
        assert_eq!(
            output.recv().await,
            Some(TransportOutput::Data(Bytes::from_static(b"$ normal shell")))
        );
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn user_cancellation_and_silent_peer_emit_the_same_abort_sequence() {
        for cancel in [true, false] {
            let folder = tempfile::tempdir().unwrap();
            let (_incoming, mut output) = mpsc::channel(16);
            let (outgoing, mut writes) = mpsc::channel(16);
            let (offers, mut prompts) = mpsc::channel::<Offer>(1);
            let transport = Peer(outgoing);
            let (_, start) = Detector::default().scan(Bytes::from(Header::hex(ZRQINIT, 0)));
            let interact = async {
                let offer = prompts.recv().await.unwrap();
                offer
                    .choose
                    .send(Selection::Receive(folder.path().to_owned()))
                    .ok()
                    .unwrap();
                if cancel {
                    offer.cancel.cancel();
                }
                let result = offer.result.await.unwrap();
                assert!(if cancel {
                    matches!(result, Err(Error::Cancelled))
                } else {
                    matches!(result, Err(Error::Timeout))
                });
                loop {
                    if writes.recv().await == Some(TransportOutput::Data(Bytes::from_static(CAN))) {
                        break;
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(
                    run(start.unwrap(), &mut output, &transport, &offers),
                    interact
                )
            })
            .await
            .unwrap();
            assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "requires the lrz and lsz programs from lrzsz in PATH"]
    async fn interoperates_with_lrzsz() {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};

        for direction in [Direction::Send, Direction::Receive] {
            let source = tempfile::tempdir().unwrap();
            let target = tempfile::tempdir().unwrap();
            let name = "zmodem-fixture.bin";
            let contents: Vec<u8> = (0..200_000).map(|byte| byte as u8).collect();
            std::fs::write(source.path().join(name), &contents).unwrap();
            let mut peer = match direction {
                Direction::Send => {
                    let mut command = Command::new("lrz");
                    command.arg("-q").current_dir(target.path());
                    command
                }
                Direction::Receive => {
                    let mut command = Command::new("lsz");
                    command.args(["-q", name]).current_dir(source.path());
                    command
                }
            }
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();

            let mut stdin = peer.stdin.take().unwrap();
            let mut stdout = peer.stdout.take().unwrap();
            let (outgoing, mut writes) = mpsc::channel(64);
            let (incoming, mut output) = mpsc::channel(64);
            let transport = Peer(outgoing);
            let writer = std::thread::spawn(move || {
                while let Some(TransportOutput::Data(bytes)) = writes.blocking_recv() {
                    if stdin.write_all(&bytes).is_err() {
                        break;
                    }
                }
            });
            let reader = std::thread::spawn(move || {
                let mut chunk = [0; 4096];
                while let Ok(read) = stdout.read(&mut chunk) {
                    if read == 0
                        || incoming
                            .blocking_send(TransportOutput::Data(Bytes::copy_from_slice(
                                &chunk[..read],
                            )))
                            .is_err()
                    {
                        break;
                    }
                }
            });

            let (offers, mut prompts) = mpsc::channel::<Offer>(1);
            let test = tokio::time::timeout(Duration::from_secs(5), async {
                let mut detector = Detector::default();
                let start = loop {
                    let Some(TransportOutput::Data(bytes)) = output.recv().await else {
                        panic!("peer ended before announcing {direction:?}");
                    };
                    if let (_, Some(start)) = detector.scan(bytes) {
                        break start;
                    }
                };
                let selection = match direction {
                    Direction::Send => Selection::Send(vec![source.path().join(name)]),
                    Direction::Receive => Selection::Receive(target.path().to_owned()),
                };
                let interact = async {
                    let offer = prompts.recv().await.unwrap();
                    assert_eq!(offer.direction, direction);
                    assert!(offer.choose.send(selection).is_ok());
                    offer.result.await.unwrap()
                };
                let (_, result) =
                    tokio::join!(run(start, &mut output, &transport, &offers), interact);
                result?;
                while peer.try_wait()?.is_none() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok::<_, Error>(())
            })
            .await;

            let _ = peer.kill();
            let status = peer.wait().unwrap();
            drop(transport);
            drop(output);
            writer.join().unwrap();
            reader.join().unwrap();
            test.unwrap_or_else(|_| panic!("lrzsz {direction:?} timed out"))
                .unwrap_or_else(|error| panic!("lrzsz {direction:?}: {error}"));
            assert!(status.success(), "lrzsz {direction:?}: {status}");
            assert_eq!(std::fs::read(target.path().join(name)).unwrap(), contents);
        }
    }
}
