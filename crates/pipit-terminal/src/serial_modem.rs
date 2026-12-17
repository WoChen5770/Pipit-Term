use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use pipit_core::{TerminalTransport, TransportOutput};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::zmodem::{
    Direction, Error, Offer, Selection, StreamProtocol, Wire, crc16, pending_offer, publish,
    valid_filename,
};

const SOH: u8 = 1;
const STX: u8 = 2;
const EOT: u8 = 4;
const ACK: u8 = 6;
const NAK: u8 = 21;
const CAN: u8 = 24;
const CRC: u8 = b'C';
const RETRIES: usize = 10;
const RESPONSE_TIME: Duration = Duration::from_secs(3);
const PACKET_TIME: Duration = Duration::from_secs(30);

pub(crate) async fn run(
    protocol: StreamProtocol,
    direction: Direction,
    output: &mut mpsc::Receiver<TransportOutput>,
    transport: &dyn TerminalTransport,
    offers: &mpsc::Sender<Offer>,
) -> (Bytes, Option<TransportOutput>) {
    let (offer, pending) = pending_offer(protocol, direction);
    let cancel = offer.cancel.clone();
    let bytes = offer.bytes.clone();
    let total = offer.total.clone();
    let mut wire = Wire::new(transport, output, &[]);
    let ymodem = protocol == StreamProtocol::Ymodem;
    let result = if offers.try_send(offer).is_ok() {
        tokio::select! {
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = async {
                match (direction, pending.selection.await?) {
                    (Direction::Send, Selection::Send(paths)) => send_files(&mut wire, ymodem, &paths, &bytes, &total).await,
                    (Direction::Receive, Selection::Receive(directory)) => receive_files(&mut wire, ymodem, &directory, &bytes, &total).await,
                    _ => Err(Error::Cancelled),
                }
            } => result,
        }
    } else {
        Err(Error::Cancelled)
    };
    if result.is_err() {
        let _ = tokio::time::timeout(Duration::from_millis(500), wire.put(&[CAN, CAN])).await;
        wire.clear_buffered();
    }
    let _ = pending.done.send(result);
    wire.finish()
}

async fn response(wire: &mut Wire<'_>) -> Result<u8, Error> {
    tokio::time::timeout(RESPONSE_TIME, async {
        let mut cancel = false;
        loop {
            let value = wire.next().await?;
            if value == CAN && cancel {
                return Err(Error::Cancelled);
            }
            if matches!(value, CRC | ACK | NAK) {
                return Ok(value);
            }
            cancel = value == CAN;
        }
    })
    .await
    .map_err(|_| Error::Timeout)?
}

async fn await_start(wire: &mut Wire<'_>, allow_checksum: bool) -> Result<bool, Error> {
    for _ in 0..RETRIES {
        match response(wire).await {
            Ok(CRC) => return Ok(true),
            Ok(NAK) if allow_checksum => return Ok(false),
            Ok(_) | Err(Error::Timeout) => {}
            Err(error) => return Err(error),
        }
    }
    Err(Error::Timeout)
}

async fn reliable_send(wire: &mut Wire<'_>, bytes: &[u8]) -> Result<(), Error> {
    for _ in 0..RETRIES {
        wire.put(bytes).await?;
        match response(wire).await {
            Ok(ACK) => return Ok(()),
            Ok(NAK) | Err(Error::Timeout) => {}
            Ok(_) => {}
            Err(error) => return Err(error),
        }
    }
    Err(Error::Timeout)
}

fn checksum(bytes: &[u8], crc: bool) -> Vec<u8> {
    if crc {
        crc16(bytes).to_be_bytes().to_vec()
    } else {
        vec![
            bytes
                .iter()
                .fold(0u8, |sum, &value| sum.wrapping_add(value)),
        ]
    }
}

fn packet(index: u8, bytes: &[u8], crc: bool, size: usize, padding: u8) -> Vec<u8> {
    let type_byte = if size == 1024 { STX } else { SOH };
    let mut frame = Vec::with_capacity(3 + size + 2);
    frame.extend([type_byte, index, !index]);
    frame.extend(bytes);
    frame.resize(3 + size, padding);
    frame.extend(checksum(&frame[3..], crc));
    frame
}

async fn send_files(
    wire: &mut Wire<'_>,
    ymodem: bool,
    paths: &[PathBuf],
    bytes: &AtomicU64,
    total: &AtomicU64,
) -> Result<(), Error> {
    if paths.is_empty() || (!ymodem && paths.len() != 1) || paths.len() > 256 {
        return Err(Error::Protocol(
            "Xmodem sends one file; Ymodem sends up to 256",
        ));
    }
    let mut files = Vec::new();
    let mut length = 0u64;
    for path in paths {
        let file = tokio::fs::File::open(path).await?;
        let metadata = file.metadata().await?;
        if !metadata.is_file() {
            return Err(Error::Protocol("choose a regular file"));
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| valid_filename(name))
            .ok_or(Error::Protocol("invalid file name"))?;
        length = length
            .checked_add(metadata.len())
            .ok_or(Error::Protocol("file length overflow"))?;
        files.push((name, metadata.len(), file));
    }
    total.store(length, Ordering::Release);
    for (name, size, mut file) in files {
        let crc = await_start(wire, !ymodem).await?;
        if ymodem {
            let metadata = format!("{name}\0{size}\0");
            let block_size = if metadata.len() > 128 { 1024 } else { 128 };
            if metadata.len() > block_size {
                return Err(Error::Protocol("Ymodem file name is too long"));
            }
            reliable_send(wire, &packet(0, metadata.as_bytes(), true, block_size, 0)).await?;
            await_start(wire, false).await?;
        }
        let mut chunk = [0u8; 1024];
        let mut remaining = size;
        let mut index = 1u8;
        while remaining != 0 {
            let maximum = if crc { 1024 } else { 128 };
            let length = remaining.min(maximum) as usize;
            let frame_bytes = if length > 128 { 1024 } else { 128 };
            file.read_exact(&mut chunk[..length]).await?;
            reliable_send(
                wire,
                &packet(index, &chunk[..length], crc, frame_bytes, 0x1a),
            )
            .await?;
            remaining -= length as u64;
            bytes.fetch_add(length as u64, Ordering::Release);
            index = index.wrapping_add(1);
        }
        reliable_send(wire, &[EOT]).await?;
    }
    if ymodem {
        await_start(wire, false).await?;
        reliable_send(wire, &packet(0, &[], true, 128, 0)).await?;
    }
    Ok(())
}

enum Frame {
    Data(u8, Vec<u8>),
    End,
}

async fn receive_packet(wire: &mut Wire<'_>, request: u8) -> Result<Frame, Error> {
    let mut request = request;
    for _ in 0..RETRIES {
        if request != 0 {
            wire.put(&[request]).await?;
        }
        let first = tokio::time::timeout(RESPONSE_TIME, wire.next()).await;
        let size = match first {
            Ok(Ok(EOT)) => return Ok(Frame::End),
            Ok(Ok(SOH)) => 128,
            Ok(Ok(STX)) => 1024,
            Ok(Ok(CAN)) => return Err(Error::Cancelled),
            Ok(Err(error)) => return Err(error),
            _ => {
                if request == 0 {
                    request = NAK;
                }
                continue;
            }
        };
        let frame = tokio::time::timeout(PACKET_TIME, async {
            let index = wire.next().await?;
            let complement = wire.next().await?;
            let mut data = vec![0; size];
            for item in &mut data {
                *item = wire.next().await?;
            }
            let digest = u16::from_be_bytes([wire.next().await?, wire.next().await?]);
            Ok::<_, Error>((index, complement, data, digest))
        })
        .await
        .map_err(|_| Error::Timeout)??;
        if frame.0 == !frame.1 && crc16(&frame.2) == frame.3 {
            return Ok(Frame::Data(frame.0, frame.2));
        }
        request = NAK;
    }
    Err(Error::Timeout)
}

async fn receive_files(
    wire: &mut Wire<'_>,
    ymodem: bool,
    directory: &Path,
    bytes: &AtomicU64,
    total: &AtomicU64,
) -> Result<(), Error> {
    for _ in 0..256 {
        let (name, size) = if ymodem {
            let Frame::Data(0, metadata) = receive_packet(wire, CRC).await? else {
                return Err(Error::Protocol("missing Ymodem filename block"));
            };
            if metadata[0] == 0 {
                return wire.put(&[ACK]).await;
            }
            let (name, size) = parse_metadata(&metadata)?;
            wire.put(&[ACK]).await?;
            total.fetch_add(size, Ordering::Release);
            (name, Some(size))
        } else {
            ("xmodem.bin".to_owned(), None)
        };
        let stage = tempfile::NamedTempFile::new_in(directory)?;
        let (file, path) = stage.into_parts();
        let mut file = tokio::fs::File::from_std(file);
        let mut index = 1u8;
        let mut written = 0u64;
        let mut request = CRC;
        loop {
            match receive_packet(wire, request).await? {
                Frame::End => {
                    if size.is_some_and(|size| written != size) {
                        return Err(Error::Protocol("truncated Ymodem file"));
                    }
                    if ymodem {
                        match receive_packet(wire, NAK).await? {
                            Frame::End => {}
                            _ => return Err(Error::Protocol("invalid Ymodem end block")),
                        }
                    }
                    file.flush().await?;
                    drop(file);
                    publish(path, directory, &name)?;
                    wire.put(&[ACK]).await?;
                    break;
                }
                Frame::Data(previous, _) if previous == index.wrapping_sub(1) => {
                    wire.put(&[ACK]).await?;
                    if ymodem && previous == 0 && written == 0 {
                        request = CRC;
                    }
                }
                Frame::Data(next, data) if next == index => {
                    request = 0;
                    let available = size.map_or(data.len(), |size| {
                        (size - written).min(data.len() as u64) as usize
                    });
                    if available == 0 {
                        return Err(Error::Protocol("data exceeds the Ymodem file size"));
                    }
                    file.write_all(&data[..available]).await?;
                    written += available as u64;
                    bytes.fetch_add(available as u64, Ordering::Release);
                    wire.put(&[ACK]).await?;
                    index = index.wrapping_add(1);
                }
                _ => return Err(Error::Protocol("unexpected modem block number")),
            }
        }
        if !ymodem {
            return Ok(());
        }
    }
    Err(Error::Protocol("too many Ymodem files"))
}

fn parse_metadata(bytes: &[u8]) -> Result<(String, u64), Error> {
    let metadata =
        std::str::from_utf8(bytes).map_err(|_| Error::Protocol("Ymodem file name is not UTF-8"))?;
    let (name, rest) = metadata
        .split_once('\0')
        .ok_or(Error::Protocol("invalid Ymodem filename block"))?;
    if !valid_filename(name) {
        return Err(Error::Protocol("invalid Ymodem file name"));
    }
    let size = rest
        .trim_end_matches('\0')
        .split_ascii_whitespace()
        .next()
        .and_then(|value| value.parse().ok())
        .filter(|&size: &u64| size <= (1 << 40))
        .ok_or(Error::Protocol("invalid Ymodem file size"))?;
    Ok((name.into(), size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zmodem::tests::Peer;

    #[tokio::test]
    async fn exchanges_128_byte_and_1k_blocks_over_the_same_serial_stream() {
        for ymodem in [false, true] {
            let source = tempfile::tempdir().unwrap();
            let target = tempfile::tempdir().unwrap();
            let input = source.path().join("firmware.bin");
            let original: Vec<u8> = (0..1201).map(|index| index as u8).collect();
            std::fs::write(&input, &original).unwrap();
            let (can_send, mut sender_in) = mpsc::channel(32);
            let (can_receive, mut receiver_in) = mpsc::channel(32);
            let sender = Peer(can_receive);
            let receiver = Peer(can_send);
            let sent = AtomicU64::new(0);
            let received = AtomicU64::new(0);
            let declared = AtomicU64::new(0);
            let local = AtomicU64::new(0);
            let send = async {
                let mut wire = Wire::new(&sender, &mut sender_in, &[]);
                send_files(&mut wire, ymodem, &[input], &sent, &local).await
            };
            let receive = async {
                let mut wire = Wire::new(&receiver, &mut receiver_in, &[]);
                receive_files(&mut wire, ymodem, target.path(), &received, &declared).await
            };
            let result = tokio::time::timeout(Duration::from_secs(4), async {
                tokio::join!(send, receive)
            })
            .await
            .unwrap();
            result.0.unwrap();
            result.1.unwrap();
            let path = target
                .path()
                .join(if ymodem { "firmware.bin" } else { "xmodem.bin" });
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(&bytes[..original.len()], original);
            if ymodem {
                assert_eq!(bytes.len(), original.len());
            } else {
                assert!(bytes[original.len()..].iter().all(|&byte| byte == 0x1a));
            }
        }
    }

    #[tokio::test]
    async fn cancelling_a_serial_offer_releases_the_wire_and_does_not_publish_a_file() {
        let directory = tempfile::tempdir().unwrap();
        let (transmitted, mut remote) = mpsc::channel(8);
        let (_remote_write, mut output) = mpsc::channel(8);
        let (offers, mut offered) = mpsc::channel(1);
        let peer = Peer(transmitted);
        let transfer = run(
            StreamProtocol::Xmodem,
            Direction::Receive,
            &mut output,
            &peer,
            &offers,
        );
        let cancel = async {
            let offer = offered.recv().await.unwrap();
            offer
                .choose
                .send(Selection::Receive(directory.path().to_owned()))
                .ok()
                .unwrap();
            assert_eq!(
                remote.recv().await,
                Some(TransportOutput::Data(Bytes::from_static(b"C")))
            );
            offer.cancel.cancel();
            assert!(matches!(offer.result.await.unwrap(), Err(Error::Cancelled)));
            assert_eq!(
                remote.recv().await,
                Some(TransportOutput::Data(Bytes::from_static(b"\x18\x18")))
            );
        };
        let ((tail, ended), ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(transfer, cancel)
        })
        .await
        .unwrap();
        assert!(tail.is_empty() && ended.is_none());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }
}
