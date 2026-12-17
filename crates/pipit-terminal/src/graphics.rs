use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageFormat, ImageReader, Limits};

use crate::GridPoint;
use crate::anchors::{AnchorId, Anchors};
use crate::sixel;

pub(crate) const MAX_WIRE_BYTES: usize = 12 * 1024 * 1024;
const CACHE_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGES: usize = 128;
const MAX_PLACEMENTS: usize = 64;
pub(crate) const MAX_PIXELS: u32 = 4 * 1024 * 1024;
pub(crate) const MAX_SIDE: u32 = 4096;

#[derive(Debug)]
pub(crate) enum WireImage {
    Kitty(Vec<u8>),
    Sixel(Vec<u8>, usize),
    Iterm(Vec<u8>),
}

#[derive(Debug)]
pub struct InlineImage {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct InlinePlacement {
    pub at: GridPoint,
    pub columns: Option<u16>,
    pub rows: Option<u16>,
    pub image: Arc<InlineImage>,
}

#[derive(Default)]
pub(crate) struct Graphics {
    worker: Option<Worker>,
    pending: HashMap<u64, Pending>,
    cached: HashMap<u64, Cached>,
    upload: Option<Upload>,
    sequence: u64,
    clock: u64,
    bytes: usize,
}

struct Worker {
    jobs: SyncSender<Job>,
    results: Receiver<Decoded>,
}

struct Job {
    id: u64,
    data: Data,
}

enum Data {
    Encoded {
        bytes: Vec<u8>,
        base64_offset: usize,
        format: u8,
        width: u32,
        height: u32,
        zlib: bool,
    },
    Sixel {
        bytes: Vec<u8>,
        separator: usize,
    },
}

struct Decoded {
    id: u64,
    frame: Option<InlineImage>,
}

struct Upload {
    parameters: HashMap<u8, String>,
    bytes: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Placement {
    at: AnchorId,
    columns: Option<u16>,
    rows: Option<u16>,
}

struct Pending {
    kitty_id: Option<u32>,
    placement: Option<Placement>,
    quiet: u8,
}

struct Cached {
    frame: Arc<InlineImage>,
    kitty_id: Option<u32>,
    placements: Vec<Placement>,
    last_access: u64,
    placed: bool,
}

fn kitty_parameter<T: std::str::FromStr>(parameters: &HashMap<u8, String>, name: u8) -> Option<T> {
    parameters.get(&name)?.parse().ok()
}

fn kitty_reply(id: Option<u32>, quiet: u8, status: &str) -> Option<String> {
    let id = id?;
    if quiet >= 2 || (quiet == 1 && status == "OK") {
        return None;
    }
    Some(format!("\x1b_Gi={id};{status}\x1b\\"))
}

impl Worker {
    fn start() -> Option<Self> {
        let (jobs, job_rx) = sync_channel::<Job>(2);
        let (results_tx, results) = sync_channel(2);
        std::thread::Builder::new()
            .name("pipit-inline-image".into())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    let frame = decode(job);
                    if results_tx.send(frame).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { jobs, results })
    }
}

impl Graphics {
    pub fn receive(
        &mut self,
        wire: WireImage,
        point: GridPoint,
        anchors: &mut Anchors,
    ) -> Option<String> {
        match wire {
            WireImage::Kitty(bytes) => self.kitty(bytes, point, anchors),
            WireImage::Sixel(bytes, separator) => self.enqueue(
                Data::Sixel { bytes, separator },
                None,
                Some((point, None, None)),
                2,
                anchors,
            ),
            WireImage::Iterm(bytes) => {
                let separator = bytes.iter().position(|&byte| byte == b':')?;
                if separator > 4096 {
                    return None;
                }
                let header = std::str::from_utf8(&bytes[10..separator]).ok()?;
                let mut columns = None;
                let mut rows = None;
                let mut inline = false;
                for parameter in header.split(';') {
                    let Some((name, value)) = parameter.split_once('=') else {
                        continue;
                    };
                    match name {
                        "inline" => inline = value == "1",
                        "width" => columns = value.parse::<u16>().ok().filter(|&n| n != 0),
                        "height" => rows = value.parse::<u16>().ok().filter(|&n| n != 0),
                        _ => {}
                    }
                }
                if inline {
                    self.enqueue(
                        Data::Encoded {
                            bytes,
                            base64_offset: separator + 1,
                            format: 100,
                            width: 0,
                            height: 0,
                            zlib: false,
                        },
                        None,
                        Some((point, columns, rows)),
                        2,
                        anchors,
                    )
                } else {
                    None
                }
            }
        }
    }

    fn kitty(&mut self, bytes: Vec<u8>, point: GridPoint, anchors: &mut Anchors) -> Option<String> {
        let separator = bytes
            .iter()
            .position(|&byte| byte == b';')
            .unwrap_or(bytes.len());
        if !(1..=4096).contains(&separator) {
            self.upload = None;
            return None;
        }
        let header = std::str::from_utf8(&bytes[1..separator]).ok()?;
        let parameters: HashMap<_, _> = header
            .split(',')
            .filter_map(|pair| {
                let (key, value) = pair.split_once('=')?;
                (key.len() == 1).then(|| (key.as_bytes()[0], value.to_owned()))
            })
            .collect();
        let more = kitty_parameter::<u8>(&parameters, b'm') == Some(1);
        let data = bytes.get(separator + 1..).unwrap_or_default();
        let mut upload = if parameters.keys().all(|&key| key == b'm') {
            self.upload.take().unwrap_or(Upload {
                parameters,
                bytes: Vec::new(),
            })
        } else {
            self.upload = None;
            Upload {
                parameters,
                bytes: Vec::new(),
            }
        };
        let kitty_id = kitty_parameter(&upload.parameters, b'i');
        let quiet = kitty_parameter(&upload.parameters, b'q').unwrap_or(0);
        if upload.bytes.len() + data.len() > MAX_WIRE_BYTES {
            return kitty_reply(
                kitty_id,
                quiet,
                "E2BIG:image exceeds the encoded data limit",
            );
        }
        upload.bytes.extend_from_slice(data);
        if more {
            self.upload = Some(upload);
            return None;
        }
        let parameters = upload.parameters;
        let action = parameters.get(&b'a').map(String::as_str).unwrap_or("t");
        let columns = kitty_parameter(&parameters, b'c').filter(|&n| n != 0);
        let rows = kitty_parameter(&parameters, b'r').filter(|&n| n != 0);
        match action {
            "d" => {
                let mode = parameters.get(&b'd').map(String::as_str).unwrap_or("a");
                let selected = |id| match mode {
                    "a" | "A" => true,
                    "i" | "I" => kitty_id.is_some() && id == kitty_id,
                    _ => false,
                };
                self.delete_selected(selected, anchors);
                kitty_reply(kitty_id, quiet, "OK")
            }
            "p" => {
                let Some(cached) = self
                    .cached
                    .values_mut()
                    .find(|entry| kitty_id.is_some() && entry.kitty_id == kitty_id)
                else {
                    return kitty_reply(kitty_id, quiet, "ENOENT:no such image");
                };
                if cached.placements.len() == MAX_PLACEMENTS {
                    return kitty_reply(kitty_id, quiet, "ENOSPC:too many placements");
                }
                cached.placed = true;
                cached.placements.push(Placement {
                    at: anchors.insert(point),
                    columns,
                    rows,
                });
                kitty_reply(kitty_id, quiet, "OK")
            }
            "t" | "T" | "q" => {
                if parameters.get(&b't').is_some_and(|medium| medium != "d") {
                    return kitty_reply(kitty_id, quiet, "ENOTSUP:only inline data is supported");
                }
                let format = kitty_parameter(&parameters, b'f').unwrap_or(32);
                let width = kitty_parameter(&parameters, b's').unwrap_or(0);
                let height = kitty_parameter(&parameters, b'v').unwrap_or(0);
                let zlib = parameters.get(&b'o').is_some_and(|value| value == "z");
                if action == "q" {
                    return kitty_reply(kitty_id, quiet, "OK");
                }
                if kitty_id.is_some() {
                    self.delete_selected(|id| id == kitty_id, anchors);
                }
                self.enqueue(
                    Data::Encoded {
                        bytes: upload.bytes,
                        base64_offset: 0,
                        format,
                        width,
                        height,
                        zlib,
                    },
                    kitty_id,
                    (action == "T").then_some((point, columns, rows)),
                    quiet,
                    anchors,
                )
            }
            _ => kitty_reply(kitty_id, quiet, "ENOTSUP:unsupported graphics action"),
        }
    }

    fn enqueue(
        &mut self,
        data: Data,
        kitty_id: Option<u32>,
        placement: Option<(GridPoint, Option<u16>, Option<u16>)>,
        quiet: u8,
        anchors: &mut Anchors,
    ) -> Option<String> {
        if self.worker.is_none() {
            self.worker = Worker::start();
        }
        self.sequence += 1;
        let id = self.sequence;
        let send_res = self.worker.as_ref()?.jobs.try_send(Job { id, data });
        if let Err(err) = send_res {
            match err {
                TrySendError::Full(_) => {
                    return kitty_reply(kitty_id, quiet, "EBUSY:graphics decoder is busy");
                }
                TrySendError::Disconnected(job) => {
                    self.worker = Worker::start();
                    if self
                        .worker
                        .as_ref()
                        .and_then(|worker| worker.jobs.try_send(job).ok())
                        .is_none()
                    {
                        return kitty_reply(kitty_id, quiet, "EBUSY:graphics decoder is busy");
                    }
                }
            }
        }
        self.pending.insert(
            id,
            Pending {
                kitty_id,
                quiet,
                placement: placement.map(|(point, columns, rows)| Placement {
                    at: anchors.insert(point),
                    columns,
                    rows,
                }),
            },
        );
        None
    }

    pub fn poll(&mut self, anchors: &mut Anchors) -> (bool, Vec<String>) {
        let mut replies = Vec::new();
        let mut changed = false;
        while let Some(decoded) = self
            .worker
            .as_ref()
            .and_then(|worker| worker.results.try_recv().ok())
        {
            let Some(pending) = self.pending.remove(&decoded.id) else {
                continue;
            };
            let status = match decoded.frame {
                Some(frame)
                    if pending
                        .placement
                        .is_none_or(|item| anchors.get(item.at).is_some()) =>
                {
                    self.bytes += frame.bgra.len();
                    self.clock += 1;
                    self.cached.insert(
                        decoded.id,
                        Cached {
                            frame: Arc::new(frame),
                            kitty_id: pending.kitty_id,
                            placements: pending.placement.into_iter().collect(),
                            last_access: self.clock,
                            placed: pending.placement.is_some(),
                        },
                    );
                    changed = true;
                    "OK"
                }
                _ => {
                    if let Some(item) = pending.placement {
                        anchors.remove(item.at);
                    }
                    "EINVAL:could not decode or place the image"
                }
            };
            replies.extend(kitty_reply(pending.kitty_id, pending.quiet, status));
        }
        self.cached.retain(|_, cached| {
            cached
                .placements
                .retain(|item| anchors.get(item.at).is_some());
            let keep = !cached.placed || !cached.placements.is_empty();
            if !keep {
                self.bytes -= cached.frame.bgra.len();
                changed = true;
            }
            keep
        });
        while self.bytes > CACHE_BYTES || self.cached.len() > MAX_IMAGES {
            let Some((&oldest, _)) = self
                .cached
                .iter()
                .min_by_key(|(_, cached)| cached.last_access)
            else {
                break;
            };
            self.evict(oldest, anchors);
            changed = true;
        }
        (changed, replies)
    }

    fn evict(&mut self, id: u64, anchors: &mut Anchors) {
        if let Some(cached) = self.cached.remove(&id) {
            self.bytes -= cached.frame.bgra.len();
            for item in cached.placements {
                anchors.remove(item.at);
            }
        }
    }

    fn delete_selected(&mut self, selected: impl Fn(Option<u32>) -> bool, anchors: &mut Anchors) {
        let removed: Vec<_> = self
            .cached
            .iter()
            .filter_map(|(&id, entry)| selected(entry.kitty_id).then_some(id))
            .collect();
        for id in removed {
            self.evict(id, anchors);
        }
        self.pending.retain(|_, pending| {
            if selected(pending.kitty_id) {
                if let Some(item) = pending.placement {
                    anchors.remove(item.at);
                }
                false
            } else {
                true
            }
        });
    }

    pub fn clear(&mut self, anchors: &mut Anchors) {
        self.upload = None;
        self.delete_selected(|_| true, anchors);
    }

    pub fn placements(
        &mut self,
        anchors: &Anchors,
        visible: std::ops::Range<i32>,
    ) -> (Vec<InlinePlacement>, Vec<u64>) {
        let mut placements = Vec::new();
        let mut ids: Vec<_> = self.cached.keys().copied().collect();
        ids.sort_unstable();
        for id in &ids {
            let cached = self.cached.get_mut(id).unwrap();
            for item in &cached.placements {
                let Some(at) = anchors.get(item.at) else {
                    continue;
                };
                // An anchor above the viewport may still have visible pixels.
                let height = i32::from(
                    item.rows
                        .unwrap_or_else(|| cached.frame.height.div_ceil(8).min(u16::MAX as u32) as u16),
                );
                if at.line >= visible.end || at.line.saturating_add(height) <= visible.start {
                    continue;
                }
                if at.line >= visible.start {
                    self.clock += 1;
                    cached.last_access = self.clock;
                }
                placements.push(InlinePlacement {
                    at,
                    columns: item.columns,
                    rows: item.rows,
                    image: Arc::clone(&cached.frame),
                });
            }
        }
        (placements, ids)
    }
}

fn decode(job: Job) -> Decoded {
    let frame = decode_pixels(job.data).map(|(width, height, mut bgra)| {
        for pixel in bgra.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        InlineImage {
            id: job.id,
            width,
            height,
            bgra,
        }
    });
    Decoded { id: job.id, frame }
}

fn decode_pixels(data: Data) -> Option<(u32, u32, Vec<u8>)> {
    let (bytes, offset, format, width, height, zlib) = match data {
        Data::Sixel { bytes, separator } => {
            return sixel::decode(&bytes[..separator], &bytes[separator + 1..]);
        }
        Data::Encoded {
            bytes,
            base64_offset,
            format,
            width,
            height,
            zlib,
        } => (bytes, base64_offset, format, width, height, zlib),
    };
    let mut decoded = STANDARD.decode(bytes.get(offset..)?).ok()?;
    if zlib {
        let mut inflated = Vec::new();
        flate2::read::ZlibDecoder::new(decoded.as_slice())
            .take((MAX_WIRE_BYTES + 1) as u64)
            .read_to_end(&mut inflated)
            .ok()?;
        if inflated.len() > MAX_WIRE_BYTES {
            return None;
        }
        decoded = inflated;
    }
    if format == 100 {
        let format = image::guess_format(&decoded).ok()?;
        if !matches!(
            format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
        ) {
            return None;
        }
        let (width, height) = ImageReader::with_format(Cursor::new(&decoded), format)
            .into_dimensions()
            .ok()?;
        pixel_count(width, height)?;
        let mut reader = ImageReader::with_format(Cursor::new(decoded), format);
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);
        return Some((width, height, reader.decode().ok()?.into_rgba8().into_raw()));
    }
    let pixels = pixel_count(width, height)?;
    let rgba = match format {
        32 if decoded.len() == pixels * 4 => decoded,
        24 if decoded.len() == pixels * 3 => decoded
            .chunks_exact(3)
            .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
            .collect(),
        _ => return None,
    };
    Some((width, height, rgba))
}

pub(crate) fn pixel_count(width: u32, height: u32) -> Option<usize> {
    let count = width.checked_mul(height)?;
    (count > 0 && count <= MAX_PIXELS && width <= MAX_SIDE && height <= MAX_SIDE)
        .then_some(count as usize)
}
