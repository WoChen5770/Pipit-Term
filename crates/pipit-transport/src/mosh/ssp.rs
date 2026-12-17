use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aes::Aes128;
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use ocb3::{
    Ocb3,
    aead::{Aead, KeyInit},
};
use pipit_core::{MoshPredictionPolicy, TerminalSize, TransportOutput};
use prost::Message;
use tokio::net::UdpSocket;

use super::MoshLinkHealth;
use crate::roaming::Io;

const VERSION: u32 = 2;
const TO_CLIENT: u64 = 1 << 63;
const FRAGMENT_BYTES: usize = 1000;
const MAX_FRAGMENTS: usize = 256;
const MAX_STATE_BYTES: usize = 512 * 1024;
const STATE_LIMIT: usize = 48;
const SEND_INTERVAL: Duration = Duration::from_millis(100);
const KEEPALIVE: Duration = Duration::from_secs(2);
const ROAM_AFTER: Duration = Duration::from_secs(8);
const SHUTDOWN: u64 = u64::MAX;

type Cipher = Ocb3<Aes128>;

#[derive(Clone, PartialEq, Message)]
struct Instruction {
    #[prost(uint32, tag = "1")]
    version: u32,
    #[prost(uint64, tag = "2")]
    old: u64,
    #[prost(uint64, tag = "3")]
    new: u64,
    #[prost(uint64, tag = "4")]
    ack: u64,
    #[prost(uint64, tag = "5")]
    discard: u64,
    #[prost(bytes, tag = "6")]
    diff: Vec<u8>,
    #[prost(bytes, tag = "7")]
    padding: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
struct Data {
    #[prost(message, repeated, tag = "1")]
    events: Vec<Event>,
}

#[derive(Clone, PartialEq, Message)]
struct Event {
    #[prost(message, optional, tag = "2")]
    bytes: Option<TerminalBytes>,
    #[prost(message, optional, tag = "3")]
    size: Option<Size>,
    #[prost(message, optional, tag = "7")]
    echo: Option<Echo>,
}

#[derive(Clone, PartialEq, Message)]
struct TerminalBytes {
    #[prost(bytes, tag = "4")]
    bytes: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
struct Size {
    #[prost(int32, tag = "5")]
    width: i32,
    #[prost(int32, tag = "6")]
    height: i32,
}

impl From<TerminalSize> for Size {
    fn from(size: TerminalSize) -> Self {
        Self {
            width: i32::from(size.cols.clamp(2, 400)),
            height: i32::from(size.rows.clamp(1, 200)),
        }
    }
}

#[derive(Clone, PartialEq, Message)]
struct Echo {
    #[prost(uint64, tag = "8")]
    sequence: u64,
}

#[derive(Default)]
struct Fragments {
    sets: BTreeMap<u64, FragmentSet>,
}

#[derive(Default)]
struct FragmentSet {
    count: Option<usize>,
    chunks: BTreeMap<usize, Vec<u8>>,
}

impl Fragments {
    fn accept(&mut self, bytes: &[u8]) -> Option<Instruction> {
        let id = u64::from_be_bytes(*bytes.first_chunk::<8>()?);
        let flag = u16::from_be_bytes(*bytes.get(8..)?.first_chunk::<2>()?);
        let index = usize::from(flag & 0x7fff);
        if index >= MAX_FRAGMENTS {
            return None;
        }
        if self.sets.len() >= 8 && !self.sets.contains_key(&id) {
            self.sets.pop_first();
        }
        let set = self.sets.entry(id).or_default();
        if flag & 0x8000 != 0 {
            set.count = Some(index + 1);
        }
        set.chunks
            .entry(index)
            .or_insert_with(|| bytes[10..].to_vec());
        let count = set.count?;
        if set.chunks.keys().take(count).copied().eq(0..count) {
            let set = self.sets.remove(&id)?;
            let compressed: Vec<u8> = set.chunks.into_values().take(count).flatten().collect();
            let mut payload = Vec::new();
            ZlibDecoder::new(compressed.as_slice())
                .take((MAX_STATE_BYTES + 1) as u64)
                .read_to_end(&mut payload)
                .ok()?;
            if payload.len() <= MAX_STATE_BYTES {
                return Instruction::decode(payload.as_slice()).ok();
            }
        }
        None
    }
}

struct Session {
    cipher: Cipher,
    packet: u64,
    fragment: u64,
    replay: BTreeSet<u64>,
    fragments: Fragments,
    started: Instant,
    received_at: Instant,
    reply_timestamp: Option<(u16, Instant)>,
    rtt_ms: u64,
    input_number: u64,
    acknowledged: u64,
    input: VecDeque<(u64, Event)>,
    input_bytes: usize,
    host_states: BTreeMap<u64, vt100::Screen>,
    remote_number: u64,
    echo: u64,
    screen: vt100::Screen,
    predictions: VecDeque<(u64, Vec<u8>)>,
    policy: MoshPredictionPolicy,
}

impl Session {
    fn new(cipher: Cipher, size: TerminalSize, policy: MoshPredictionPolicy) -> Self {
        let size = Size::from(size);
        let screen = vt100::Parser::new(
            NonZeroU16::new(size.height as u16).unwrap(),
            NonZeroU16::new(size.width as u16).unwrap(),
            0,
        )
        .screen()
        .clone();
        let now = Instant::now();
        let mut session = Self {
            cipher,
            packet: 0,
            fragment: 0,
            replay: BTreeSet::new(),
            fragments: Fragments::default(),
            started: now,
            received_at: now,
            reply_timestamp: None,
            rtt_ms: 0,
            input_number: 0,
            acknowledged: 0,
            input: VecDeque::new(),
            input_bytes: 0,
            host_states: BTreeMap::from([(0, screen.clone())]),
            remote_number: 0,
            echo: 0,
            screen,
            predictions: VecDeque::new(),
            policy,
        };
        session.resize(size);
        session
    }

    fn resize(&mut self, size: Size) {
        self.predictions.clear();
        self.enqueue(Event {
            size: Some(size),
            ..Default::default()
        });
    }

    fn enqueue(&mut self, event: Event) -> u64 {
        self.input_number += 1;
        self.input.push_back((self.input_number, event));
        self.input_number
    }

    fn input(&mut self, bytes: Vec<u8>) {
        self.input_bytes += bytes.len();
        let predict = matches!(
            self.policy,
            MoshPredictionPolicy::Always | MoshPredictionPolicy::Experimental
        ) || (self.policy == MoshPredictionPolicy::Adaptive && self.rtt_ms >= 80);
        let compatible =
            predict && bytes.len() <= 32 && bytes.iter().all(|byte| (0x20..0x7f).contains(byte));
        let sequence = self.enqueue(Event {
            bytes: Some(TerminalBytes {
                bytes: bytes.clone(),
            }),
            ..Default::default()
        });
        if compatible {
            self.predictions.push_back((sequence, bytes));
            self.predictions.truncate(64);
        } else {
            self.predictions.clear();
        }
    }

    fn nonce(packet: u64) -> [u8; 12] {
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&packet.to_be_bytes());
        nonce
    }

    fn millis(&self) -> u16 {
        (self.started.elapsed().as_millis() % u128::from(u16::MAX)) as u16
    }

    async fn send(&mut self, socket: &UdpSocket, shutdown: bool) -> io::Result<()> {
        use rand::RngCore as _;
        let mut padding = vec![0u8; 12];
        rand::rngs::OsRng.fill_bytes(&mut padding);
        let data = Data {
            events: self.input.iter().map(|(_, event)| event.clone()).collect(),
        };
        let instruction = Instruction {
            version: VERSION,
            old: self.acknowledged,
            new: if shutdown {
                SHUTDOWN
            } else {
                self.input_number
            },
            ack: self.remote_number,
            discard: self.acknowledged,
            diff: data.encode_to_vec(),
            padding,
        };
        let mut compressor = ZlibEncoder::new(Vec::new(), Compression::fast());
        compressor.write_all(&instruction.encode_to_vec())?;
        let compressed = compressor.finish()?;
        self.fragment += 1;
        let chunks = compressed.chunks(FRAGMENT_BYTES);
        let last = chunks.len() - 1;
        for (index, chunk) in chunks.enumerate() {
            self.packet += 1;
            if self.packet >= TO_CLIENT {
                return Err(io::Error::other("Mosh packet sequence expired"));
            }
            let mut plaintext = Vec::with_capacity(14 + chunk.len());
            plaintext.extend(self.millis().to_be_bytes());
            let reply = self
                .reply_timestamp
                .filter(|(_, received)| received.elapsed() < Duration::from_secs(1))
                .map_or(u16::MAX, |(stamp, received)| {
                    stamp.wrapping_add(received.elapsed().as_millis() as u16)
                });
            plaintext.extend(reply.to_be_bytes());
            plaintext.extend(self.fragment.to_be_bytes());
            let flag = index as u16 | if index == last { 0x8000 } else { 0 };
            plaintext.extend(flag.to_be_bytes());
            plaintext.extend(chunk);
            let encrypted = self
                .cipher
                .encrypt(&Self::nonce(self.packet).into(), plaintext.as_slice())
                .map_err(|_| io::Error::other("Mosh packet encryption failed"))?;
            let mut packet = self.packet.to_be_bytes().to_vec();
            packet.extend(encrypted);
            socket.send(&packet).await?;
        }
        Ok(())
    }

    fn receive(&mut self, packet: &[u8], health: &MoshLinkHealth) -> Option<bool> {
        let number = u64::from_be_bytes(*packet.first_chunk::<8>()?);
        if number & TO_CLIENT == 0
            || self.replay.contains(&number)
            || self
                .replay
                .last()
                .is_some_and(|&latest| number < latest.saturating_sub(1024))
        {
            return None;
        }
        let payload = self
            .cipher
            .decrypt(&Self::nonce(number).into(), &packet[8..])
            .ok()?;
        let stamp = u16::from_be_bytes(*payload.first_chunk::<2>()?);
        let reply = u16::from_be_bytes(*payload.get(2..)?.first_chunk::<2>()?);
        if reply != u16::MAX {
            let elapsed = self.millis().wrapping_sub(reply);
            if elapsed < 5000 {
                self.rtt_ms = (self.rtt_ms * 3 + u64::from(elapsed)) / 4;
            }
        }
        self.received_at = Instant::now();
        self.reply_timestamp = Some((stamp, self.received_at));
        health.record_contact(pipit_core::now_ms().max(0) as u64, self.rtt_ms);
        self.replay.insert(number);
        while self.replay.len() > 1024 {
            self.replay.pop_first();
        }
        let packet = self.fragments.accept(payload.get(4..)?)?;
        if packet.version != VERSION {
            return None;
        }
        if packet.ack > self.acknowledged && packet.ack <= self.input_number {
            self.acknowledged = packet.ack;
            while self
                .input
                .front()
                .is_some_and(|(sequence, _)| *sequence <= packet.ack)
            {
                if let Some((_, event)) = self.input.pop_front() {
                    self.input_bytes -= event.bytes.map_or(0, |data| data.bytes.len());
                }
            }
        }
        if packet.new == SHUTDOWN {
            self.remote_number = SHUTDOWN;
            return Some(true);
        }
        if packet.new >= self.remote_number && packet.new > packet.old {
            let old = self.host_states.get(&packet.old)?;
            let (rows, cols) = old.size();
            let mut parser = vt100::Parser::new(rows, cols, 0);
            *parser.screen_mut() = old.clone();
            for event in Data::decode(packet.diff.as_slice()).ok()?.events {
                if let Some(data) = event.bytes {
                    parser.process(&data.bytes);
                }
                if let Some(size) = event.size
                    && (1..=200).contains(&size.height)
                    && (2..=400).contains(&size.width)
                {
                    parser.set_size(
                        NonZeroU16::new(size.height as u16).unwrap(),
                        NonZeroU16::new(size.width as u16).unwrap(),
                    );
                }
                if let Some(echo) = event.echo {
                    self.echo = self.echo.max(echo.sequence.min(self.input_number));
                }
            }
            self.predictions
                .retain(|(sequence, _)| *sequence > self.echo);
            self.remote_number = packet.new;
            self.screen = parser.screen().clone();
            self.host_states.insert(packet.new, self.screen.clone());
        }
        self.host_states
            .retain(|&sequence, _| sequence >= packet.discard || sequence == self.remote_number);
        while self.host_states.len() > STATE_LIMIT {
            self.host_states.pop_first();
        }
        Some(false)
    }

    fn presentation(&self) -> vt100::Screen {
        if self.predictions.is_empty() || self.screen.alternate_screen() {
            return self.screen.clone();
        }
        let (rows, cols) = self.screen.size();
        let column = self.screen.cursor_position().1;
        let capacity = usize::from(cols.get().saturating_sub(column + 1));
        let mut parser = vt100::Parser::new(rows, cols, 0);
        *parser.screen_mut() = self.screen.clone();
        let text: Vec<_> = self
            .predictions
            .iter()
            .flat_map(|(_, bytes)| bytes.iter().copied())
            .take(capacity)
            .collect();
        parser.process(&text);
        parser.screen().clone()
    }
}

pub(super) async fn socket(address: SocketAddr) -> io::Result<UdpSocket> {
    let bind_to = if address.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(bind_to).await?;
    socket.connect(address).await?;
    Ok(socket)
}

pub(super) async fn run(
    address: SocketAddr,
    mut udp: UdpSocket,
    key: &[u8; 16],
    mut io: Io,
    health: Arc<MoshLinkHealth>,
    policy: MoshPredictionPolicy,
) {
    let size = *io.size.borrow_and_update();
    let mut session = Session::new(Cipher::new(key.into()), size, policy);
    let mut displayed = session.screen.clone();
    let mut timer = tokio::time::interval(SEND_INTERVAL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut buffer = [0u8; 1500];
    let mut last_send = None;
    let mut last_rebind = Instant::now();
    let mut reported_remote = 0;
    let mut remote_closed = false;
    loop {
        tokio::select! {
            _ = io.stop.cancelled() => break,
            input = io.input.recv(), if session.input_bytes < 96 * 1024 => {
                let Some(input) = input else { break };
                if !input.is_empty() { session.input(input); }
            }
            changed = io.size.changed(), if session.input.len() < 2048 => {
                if changed.is_err() { break; }
                let size = Size::from(*io.size.borrow_and_update());
                session.resize(size);
            }
            update = udp.recv(&mut buffer) => {
                if let Ok(length) = update
                    && let Some(closed) = session.receive(&buffer[..length], &health)
                {
                    remote_closed = closed;
                    if closed { break; }
                }
            }
            _ = timer.tick() => {
                if session.received_at.elapsed() >= ROAM_AFTER && last_rebind.elapsed() >= ROAM_AFTER {
                    if let Ok(next) = socket(address).await {
                        udp = next;
                        health.record_roaming_rebind();
                    }
                    last_rebind = Instant::now();
                }
                if last_send.is_none_or(|last: Instant| last.elapsed() >= KEEPALIVE)
                    || session.input_number > session.acknowledged
                    || reported_remote != session.remote_number
                {
                    if session.send(&udp, false).await.is_ok() {
                        reported_remote = session.remote_number;
                    }
                    last_send = Some(Instant::now());
                }
            }
        }
        let next = session.presentation();
        let frame = if next.size() == displayed.size() {
            next.state_diff(&displayed)
        } else {
            next.state_formatted()
        };
        displayed = next;
        if !frame.is_empty() {
            tokio::select! {
                _ = io.stop.cancelled() => break,
                result = io.output.send(TransportOutput::Data(frame.into())) => {
                    if result.is_err() { break; }
                }
            }
        }
    }
    let _ = tokio::time::timeout(
        Duration::from_millis(250),
        session.send(&udp, !remote_closed),
    )
    .await;
    let _ = io.output.try_send(TransportOutput::Exited(None));
    io.stop.cancel();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn authenticated_instruction(key: &[u8; 16], instruction: Instruction, packet: u64) -> Vec<u8> {
        let mut compressor = ZlibEncoder::new(Vec::new(), Compression::fast());
        compressor.write_all(&instruction.encode_to_vec()).unwrap();
        let mut content = vec![0, 7, 255, 255];
        content.extend(packet.to_be_bytes());
        content.extend(0x8000u16.to_be_bytes());
        content.extend(compressor.finish().unwrap());
        let mut output = packet.to_be_bytes().to_vec();
        output.extend(
            Cipher::new(key.into())
                .encrypt(&Session::nonce(packet).into(), content.as_slice())
                .unwrap(),
        );
        output
    }

    #[test]
    fn authenticated_state_reconciles_prediction_and_tracks_replay() {
        let key = [14; 16];
        let mut client = Session::new(
            Cipher::new((&key).into()),
            TerminalSize::new(80, 24),
            MoshPredictionPolicy::Always,
        );
        client.input(b"x".to_vec());
        assert!(client.presentation().contents().starts_with('x'));
        let diff = Data {
            events: vec![
                Event {
                    bytes: Some(TerminalBytes {
                        bytes: b"replacement".to_vec(),
                    }),
                    ..Default::default()
                },
                Event {
                    echo: Some(Echo { sequence: 2 }),
                    ..Default::default()
                },
            ],
        }
        .encode_to_vec();
        let update = Instruction {
            version: VERSION,
            new: 1,
            ack: 2,
            diff,
            ..Default::default()
        };
        let accepted = authenticated_instruction(&key, update, TO_CLIENT | 1);
        let health = MoshLinkHealth::default();
        assert_eq!(client.receive(&accepted, &health), Some(false));
        assert!(client.input.is_empty());
        assert!(client.presentation().contents().starts_with("replacement"));
        assert_eq!(client.receive(&accepted, &health), None);
        let mut changed = accepted;
        changed[7] ^= 2;
        assert_eq!(client.receive(&changed, &health), None);
        assert!(health.last_contact_ms() > 0);
    }
}
