use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use md5::{Digest, Md5};
use pipit_core::{TerminalTransport, TransportOutput};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::zmodem::{
    Direction, Error, Offer, Selection, StreamProtocol, Wire, pending_offer, publish,
    valid_filename,
};

const TRIGGER: &[u8] = b"\x1b[s::TRZSZ:TRANSFER:";
const TRIGGER_WAIT: Duration = Duration::from_millis(200);
const TIMEOUT: Duration = Duration::from_secs(25);
const MAX_DATA: usize = 8 * 1024 * 1024;
const MAX_LINE: usize = 12 * 1024 * 1024;
const MAX_FILES: u64 = 1024;

#[derive(Default)]
pub(crate) struct Detector {
    buffered: Vec<u8>,
    last: Option<Instant>,
}

pub(crate) struct Start {
    direction: Direction,
    windows: bool,
    rest: Bytes,
}

impl Detector {
    pub fn scan(&mut self, data: Bytes) -> (Bytes, Option<Start>) {
        if data.is_empty() {
            return (data, None);
        }
        let mut data = if self.buffered.is_empty() {
            data.to_vec()
        } else {
            let mut retained = std::mem::take(&mut self.buffered);
            retained.extend_from_slice(&data);
            retained
        };
        let position = data
            .windows(TRIGGER.len())
            .position(|bytes| bytes == TRIGGER);
        if let Some(position) = position {
            let tail = &data[position + TRIGGER.len()..];
            if let Some(end) = tail.iter().position(|&byte| byte == b'\n') {
                let marker = std::str::from_utf8(&tail[..end]).ok().map(str::trim_end);
                if let Some((direction, windows)) = marker.and_then(parse_marker) {
                    let rest = Bytes::copy_from_slice(&tail[end + 1..]);
                    data.truncate(position);
                    self.last = None;
                    return (
                        data.into(),
                        Some(Start {
                            direction,
                            windows,
                            rest,
                        }),
                    );
                }
                return (data.into(), None);
            }
            if tail.len() < 128 {
                self.buffered = data.split_off(position);
                self.last = Some(Instant::now());
                return (data.into(), None);
            }
        }
        if let Some(length) = (1..TRIGGER.len().min(data.len() + 1))
            .rev()
            .find(|&length| data.ends_with(&TRIGGER[..length]))
        {
            self.buffered = data.split_off(data.len() - length);
            self.last = Some(Instant::now());
        }
        (data.into(), None)
    }

    pub fn flush(&mut self) -> Vec<u8> {
        self.last = None;
        std::mem::take(&mut self.buffered)
    }

    pub fn flush_if_idle(&mut self) -> Option<Vec<u8>> {
        self.last
            .filter(|last| last.elapsed() >= TRIGGER_WAIT)
            .map(|_| self.flush())
    }
}

fn parse_marker(marker: &str) -> Option<(Direction, bool)> {
    let mut fields = marker.split(':');
    let direction = match fields.next()? {
        "R" | "D" => Direction::Send,
        "S" => Direction::Receive,
        _ => return None,
    };
    let release = fields.next()?;
    if release.split('.').count() != 3
        || !release.split('.').all(|part| part.parse::<u32>().is_ok())
    {
        return None;
    }
    let id = fields.next().unwrap_or_default();
    if !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((
        direction,
        id == "1" || (id.len() == 13 && id.ends_with("10")),
    ))
}

pub(crate) async fn run(
    start: Start,
    output: &mut mpsc::Receiver<TransportOutput>,
    transport: &dyn TerminalTransport,
    offers: &mpsc::Sender<Offer>,
) -> (Bytes, Option<TransportOutput>) {
    let (offer, pending) = pending_offer(StreamProtocol::Trzsz, start.direction);
    let (bytes, total, cancel) = (
        offer.bytes.clone(),
        offer.total.clone(),
        offer.cancel.clone(),
    );
    let mut wire = Transfer {
        wire: Wire::new(transport, output, &start.rest),
        newline: if start.windows { "!\n" } else { "\n" },
        announced: false,
    };
    let result = if offers.try_send(offer).is_ok() {
        tokio::select! {
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = async {
                let selection = pending.selection.await?;
                wire.action(true).await?;
                wire.announced = true;
                let config = wire.config().await?;
                match (start.direction, selection) {
                    (Direction::Send, Selection::Send(paths)) => wire.send_files(&paths, &config, &bytes, &total).await?,
                    (Direction::Receive, Selection::Receive(directory)) => wire.receive_files(&directory, &bytes, &total).await?,
                    _ => return Err(Error::Cancelled),
                }
                wire.send_data("EXIT", b"File transfer complete").await
            } => result,
        }
    } else {
        Err(Error::Cancelled)
    };
    if let Err(error) = &result {
        let _ = tokio::time::timeout(Duration::from_millis(750), async {
            if wire.announced {
                wire.send_data("fail", error.to_string().as_bytes()).await
            } else {
                wire.action(false).await
            }
        })
        .await;
        wire.wire.clear_buffered();
    }
    let _ = pending.done.send(result);
    wire.wire.finish()
}

struct Transfer<'a> {
    wire: Wire<'a>,
    newline: &'static str,
    announced: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Config {
    binary: bool,
    directory: bool,
    protocol: u8,
    bufsize: usize,
    fork: bool,
}

impl Transfer<'_> {
    async fn action(&mut self, confirm: bool) -> Result<(), Error> {
        let action = serde_json::json!({
            "lang": "rust", "version": "1.1.0", "confirm": confirm,
            "newline": self.newline, "protocol": 1, "binary": false,
            "support_dir": false, "tunnel": false, "fork": false,
        });
        self.send_data("ACT", action.to_string().as_bytes()).await
    }

    async fn config(&mut self) -> Result<Config, Error> {
        let data = self.data("CFG", 16 * 1024).await?;
        let config = serde_json::from_slice::<Config>(&data)
            .map_err(|_| Error::Protocol("invalid Trzsz configuration"))?;
        if config.binary || config.directory || config.protocol > 1 || config.fork {
            return Err(Error::Protocol(
                "use Trzsz without binary, directory or background options",
            ));
        }
        Ok(config)
    }

    async fn line(&mut self, kind: &str, value: &[u8]) -> Result<(), Error> {
        let mut bytes = Vec::with_capacity(kind.len() + value.len() + 4);
        bytes.extend(b"#");
        bytes.extend(kind.as_bytes());
        bytes.extend(b":");
        bytes.extend(value);
        bytes.extend(self.newline.as_bytes());
        self.wire.put(&bytes).await
    }

    async fn send_data(&mut self, kind: &str, value: &[u8]) -> Result<(), Error> {
        let mut compressed = ZlibEncoder::new(Vec::new(), Compression::fast());
        compressed.write_all(value)?;
        self.line(kind, STANDARD.encode(compressed.finish()?).as_bytes())
            .await
    }

    async fn read_line(&mut self, kind: &str, limit: usize) -> Result<Vec<u8>, Error> {
        tokio::time::timeout(TIMEOUT, async {
            let mut bytes = Vec::new();
            loop {
                let byte = self.wire.next().await?;
                if byte == b'\x03' {
                    return Err(Error::Cancelled);
                }
                if byte == b'\n' {
                    while matches!(bytes.last(), Some(b'\r' | b'!')) {
                        bytes.pop();
                    }
                    let Some(start) = bytes.iter().position(|&byte| byte == b'#') else {
                        bytes.clear();
                        continue;
                    };
                    let payload = &bytes[start + 1..];
                    let colon = payload
                        .iter()
                        .position(|&byte| byte == b':')
                        .ok_or(Error::Protocol("invalid Trzsz frame"))?;
                    let (tag, value) = (&payload[..colon], &payload[colon + 1..]);
                    if matches!(tag, b"fail" | b"FAIL" | b"EXIT") {
                        return Err(Error::Cancelled);
                    }
                    if tag != kind.as_bytes() {
                        return Err(Error::Protocol("unexpected Trzsz frame"));
                    }
                    return Ok(value.to_vec());
                }
                if bytes.len() >= limit {
                    return Err(Error::Protocol("Trzsz frame exceeds the supported size"));
                }
                bytes.push(byte);
            }
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    async fn number(&mut self, kind: &str) -> Result<u64, Error> {
        let data = self.read_line(kind, 4096).await?;
        std::str::from_utf8(&data)
            .ok()
            .and_then(|data| data.parse().ok())
            .ok_or(Error::Protocol("invalid Trzsz number"))
    }

    async fn data(&mut self, kind: &str, limit: usize) -> Result<Vec<u8>, Error> {
        let encoded = self
            .read_line(kind, (limit * 2).clamp(8192, MAX_LINE))
            .await?;
        let compressed = STANDARD
            .decode(encoded)
            .map_err(|_| Error::Protocol("invalid Trzsz base64 data"))?;
        let mut decoded = Vec::new();
        ZlibDecoder::new(compressed.as_slice())
            .take((limit + 1) as u64)
            .read_to_end(&mut decoded)?;
        if decoded.len() > limit {
            return Err(Error::Protocol("Trzsz data exceeds the supported size"));
        }
        Ok(decoded)
    }

    async fn number_request(&mut self, kind: &str, value: u64) -> Result<(), Error> {
        self.line(kind, value.to_string().as_bytes()).await?;
        if self.number("SUCC").await? != value {
            return Err(Error::Protocol("incorrect Trzsz acknowledgement"));
        }
        Ok(())
    }

    async fn acknowledge(&mut self, value: u64) -> Result<(), Error> {
        self.line("SUCC", value.to_string().as_bytes()).await
    }

    async fn send_files(
        &mut self,
        paths: &[PathBuf],
        config: &Config,
        progress: &AtomicU64,
        total: &AtomicU64,
    ) -> Result<(), Error> {
        if paths.is_empty() || paths.len() as u64 > MAX_FILES {
            return Err(Error::Protocol("invalid Trzsz file count"));
        }
        self.number_request("NUM", paths.len() as u64).await?;
        let capacity = if config.bufsize == 0 {
            32 * 1024
        } else {
            config.bufsize.min(64 * 1024)
        };
        let mut chunk = vec![0u8; capacity];
        for path in paths {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| valid_filename(name))
                .ok_or(Error::Protocol("invalid Trzsz filename"))?;
            let mut file = tokio::fs::File::open(path).await?;
            let meta = file.metadata().await?;
            if !meta.is_file() {
                return Err(Error::Protocol("choose a regular file"));
            }
            let size = meta.len();
            total.fetch_add(size, Ordering::Release);
            self.send_data("NAME", name.as_bytes()).await?;
            let _ = self.data("SUCC", 1024).await?;
            self.number_request("SIZE", size).await?;
            let mut remaining = size;
            let mut digest = Md5::new();
            while remaining > 0 {
                let length = remaining.min(chunk.len() as u64) as usize;
                file.read_exact(&mut chunk[..length]).await?;
                self.send_data("DATA", &chunk[..length]).await?;
                if self.number("SUCC").await? != length as u64 {
                    return Err(Error::Protocol("incorrect Trzsz data acknowledgement"));
                }
                digest.update(&chunk[..length]);
                remaining -= length as u64;
                progress.fetch_add(length as u64, Ordering::Release);
            }
            let digest = digest.finalize();
            self.send_data("MD5", &digest).await?;
            if self.data("SUCC", 16).await? != digest.as_slice() {
                return Err(Error::Checksum);
            }
        }
        Ok(())
    }

    async fn receive_files(
        &mut self,
        directory: &Path,
        progress: &AtomicU64,
        total: &AtomicU64,
    ) -> Result<(), Error> {
        let count = self.number("NUM").await?;
        if !(1..=MAX_FILES).contains(&count) {
            return Err(Error::Protocol("invalid Trzsz file count"));
        }
        self.acknowledge(count).await?;
        for _ in 0..count {
            let raw = self.data("NAME", 4096).await?;
            let name = std::str::from_utf8(&raw)
                .ok()
                .filter(|name| valid_filename(name))
                .ok_or(Error::Protocol("invalid Trzsz filename"))?;
            let stage = tempfile::NamedTempFile::new_in(directory)?;
            let (file, path) = stage.into_parts();
            let mut file = tokio::fs::File::from_std(file);
            self.send_data("SUCC", name.as_bytes()).await?;
            let size = self.number("SIZE").await?;
            if size > (1 << 40) {
                return Err(Error::Protocol("Trzsz file exceeds 1 TiB"));
            }
            total.fetch_add(size, Ordering::Release);
            self.acknowledge(size).await?;
            let mut remaining = size;
            let mut digest = Md5::new();
            while remaining > 0 {
                let chunk = self
                    .data("DATA", remaining.min(MAX_DATA as u64) as usize)
                    .await?;
                if chunk.is_empty() {
                    return Err(Error::Protocol("empty Trzsz data frame"));
                }
                file.write_all(&chunk).await?;
                digest.update(&chunk);
                remaining -= chunk.len() as u64;
                progress.fetch_add(chunk.len() as u64, Ordering::Release);
                self.acknowledge(chunk.len() as u64).await?;
            }
            let expected = self.data("MD5", 16).await?;
            let actual = digest.finalize();
            if expected != actual.as_slice() {
                return Err(Error::Checksum);
            }
            file.flush().await?;
            drop(file);
            publish(path, directory, name)?;
            self.send_data("SUCC", &actual).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zmodem::tests::Peer;

    #[test]
    fn trigger_is_fragmented_and_only_consumes_its_own_line() {
        let raw = b"shell\r\n\x1b[s::TRZSZ:TRANSFER:S:1.1.9:0000000000000:0\r\n#CFG:example\n";
        for split in 1..raw.len() - b"#CFG:example\n".len() {
            let mut detector = Detector::default();
            let (before, first) = detector.scan(Bytes::copy_from_slice(&raw[..split]));
            assert!(first.is_none());
            let (after, second) = detector.scan(Bytes::copy_from_slice(&raw[split..]));
            assert_eq!([before.as_ref(), after.as_ref()].concat(), b"shell\r\n");
            assert_eq!(second.unwrap().rest, "#CFG:example\n");
        }
    }

    #[tokio::test]
    async fn standard_frames_send_two_files_with_progress_and_no_overwrite() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let paths = [
            source.path().join("first.bin"),
            source.path().join("second.bin"),
        ];
        let sample: Vec<u8> = (0..100_001).map(|index| index as u8).collect();
        std::fs::write(&paths[0], &sample).unwrap();
        std::fs::write(&paths[1], b"two").unwrap();
        std::fs::write(target.path().join("first.bin"), b"existing").unwrap();
        let (to_sender, mut sender_rx) = mpsc::channel(64);
        let (to_receiver, mut receiver_rx) = mpsc::channel(64);
        let sender = Peer(to_receiver);
        let receiver = Peer(to_sender);
        let sent = AtomicU64::new(0);
        let received = AtomicU64::new(0);
        let sender_total = AtomicU64::new(0);
        let receiver_total = AtomicU64::new(0);
        let send = async {
            let mut link = Transfer {
                wire: Wire::new(&sender, &mut sender_rx, &[]),
                newline: "\n",
                announced: true,
            };
            link.send_files(&paths, &Config::default(), &sent, &sender_total)
                .await
        };
        let receive = async {
            let mut link = Transfer {
                wire: Wire::new(&receiver, &mut receiver_rx, &[]),
                newline: "\n",
                announced: true,
            };
            link.receive_files(target.path(), &received, &receiver_total)
                .await
        };
        let (sent_result, received_result) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(send, receive)
        })
        .await
        .unwrap();
        sent_result.unwrap();
        received_result.unwrap();
        assert_eq!(sent.load(Ordering::Relaxed), 100_004);
        assert_eq!(
            sent.load(Ordering::Relaxed),
            received.load(Ordering::Relaxed)
        );
        assert_eq!(
            std::fs::read(target.path().join("first.bin")).unwrap(),
            b"existing"
        );
        assert_eq!(
            std::fs::read(target.path().join("first (1).bin")).unwrap(),
            sample
        );
        assert_eq!(
            std::fs::read(target.path().join("second.bin")).unwrap(),
            b"two"
        );
    }
}

#[cfg(all(test, unix))]
mod interoperability {
    use super::*;

    #[tokio::test]
    #[ignore = "requires upstream trz and tsz executables"]
    async fn interoperates_with_upstream_trz_and_tsz() {
        use pipit_transport::{LocalPtyConfig, LocalPtyTransport};

        let send_program = std::env::var("PIPIT_TEST_TRZ").unwrap_or_else(|_| "trz".into());
        let receive_program = std::env::var("PIPIT_TEST_TSZ").unwrap_or_else(|_| "tsz".into());
        for direction in [Direction::Send, Direction::Receive] {
            let source = tempfile::tempdir().unwrap();
            let target = tempfile::tempdir().unwrap();
            let name = "trzsz-fixture.bin";
            let contents: Vec<_> = (0..180_001).map(|number| number as u8).collect();
            std::fs::write(source.path().join(name), &contents).unwrap();
            let (command, arguments, directory) = match direction {
                Direction::Send => (&send_program, vec!["-q".into()], target.path()),
                Direction::Receive => (
                    &receive_program,
                    vec!["-q".into(), name.into()],
                    source.path(),
                ),
            };
            let transport = LocalPtyTransport::spawn(
                LocalPtyConfig::command(command, arguments).with_cwd(directory),
            )
            .unwrap();
            let mut output = transport.take_output_rx().unwrap();
            let (offers, mut prompt) = mpsc::channel(1);
            let result = tokio::time::timeout(Duration::from_secs(8), async {
                let mut detector = Detector::default();
                let start = loop {
                    let Some(TransportOutput::Data(data)) = output.recv().await else {
                        panic!("{command} ended before announcing a transfer");
                    };
                    if let (_, Some(start)) = detector.scan(data) {
                        break start;
                    }
                };
                let select = async {
                    let offer: Offer = prompt.recv().await.unwrap();
                    assert_eq!(offer.direction, direction);
                    let choice = match direction {
                        Direction::Send => Selection::Send(vec![source.path().join(name)]),
                        Direction::Receive => Selection::Receive(target.path().to_owned()),
                    };
                    assert!(offer.choose.send(choice).is_ok());
                    offer.result.await.unwrap()
                };
                let (_, result) =
                    tokio::join!(run(start, &mut output, &transport, &offers), select);
                result?;
                while let Some(output) = output.recv().await {
                    if let TransportOutput::Exited(code) = output {
                        assert!(
                            code.is_none_or(|value| value == 0),
                            "{command} exit {code:?}"
                        );
                        break;
                    }
                }
                Ok::<(), Error>(())
            })
            .await;
            transport.close().unwrap();
            result.unwrap().unwrap();
            assert_eq!(std::fs::read(target.path().join(name)).unwrap(), contents);
        }
    }
}
