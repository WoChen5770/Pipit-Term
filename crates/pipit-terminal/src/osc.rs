use crate::command_blocks::CommandMark;
use crate::graphics::{MAX_WIRE_BYTES, WireImage};

/// Lightweight streaming scanner for escape sequences that `alacritty_terminal`
/// does not surface directly as events:
/// - DECSET 2026 synchronized output (`CSI ? 2026 h` / `CSI ? 2026 l`)
/// - OSC 7 working directory (`ESC ] 7 ; file://host/path (BEL | ST)`)
/// - OSC 8 hyperlink URLs (`ESC ] 8 ; params ; uri (BEL | ST)`)
#[derive(Debug, Default)]
pub(crate) struct SidebandScanner {
    state: ScanState,
    buf: Vec<u8>,
    overflow: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    #[default]
    Ground,
    Escape,
    Csi,
    String(StringKind),
    StringEscape(StringKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StringKind {
    Osc,
    Apc,
    Dcs,
    Ignored,
}

#[derive(Debug)]
pub(crate) enum SidebandSignal {
    SyncUpdateStart,
    SyncUpdateEnd,
    CwdChanged(String),
    Hyperlink(String),
    Command(CommandMark),
    Image(WireImage),
    Reset,
}

impl SidebandScanner {
    /// Offsets are exclusive, so the emulator can consume text up through a
    /// marker before capturing the cursor position at the marker.
    pub fn scan(&mut self, bytes: &[u8]) -> Vec<(usize, SidebandSignal)> {
        let mut signals = Vec::new();
        for (offset, &byte) in bytes.iter().enumerate() {
            let signal = match self.state {
                ScanState::Ground if byte == 0x1b => {
                    self.state = ScanState::Escape;
                    None
                }
                ScanState::Ground => None,
                ScanState::Escape => self.escape(byte),
                ScanState::Csi if (0x40..=0x7e).contains(&byte) => {
                    self.state = ScanState::Ground;
                    match (self.buf.as_slice(), byte) {
                        (b"?2026", b'h') => Some(SidebandSignal::SyncUpdateStart),
                        (b"?2026", b'l') => Some(SidebandSignal::SyncUpdateEnd),
                        (b"3", b'J') => Some(SidebandSignal::Reset),
                        _ => None,
                    }
                }
                ScanState::Csi if byte == 0x1b => {
                    self.state = ScanState::Escape;
                    None
                }
                ScanState::Csi if self.buf.len() < 32 => {
                    self.buf.push(byte);
                    None
                }
                ScanState::Csi => None,
                ScanState::String(kind) => match byte {
                    0x1b => {
                        self.state = ScanState::StringEscape(kind);
                        None
                    }
                    0x07 if kind == StringKind::Osc => self.finish(kind),
                    0x18 | 0x1a => {
                        self.state = ScanState::Ground;
                        self.buf.clear();
                        None
                    }
                    _ => {
                        self.collect(kind, byte);
                        None
                    }
                },
                ScanState::StringEscape(kind) if byte == b'\\' => self.finish(kind),
                ScanState::StringEscape(_) => self.escape(byte),
            };
            if let Some(signal) = signal {
                signals.push((offset + 1, signal));
            }
        }
        signals
    }

    fn escape(&mut self, byte: u8) -> Option<SidebandSignal> {
        self.buf.clear();
        self.overflow = false;
        self.state = match byte {
            b'[' => ScanState::Csi,
            b']' => ScanState::String(StringKind::Osc),
            b'_' => ScanState::String(StringKind::Apc),
            b'P' => ScanState::String(StringKind::Dcs),
            b'^' | b'X' => ScanState::String(StringKind::Ignored),
            0x1b => ScanState::Escape,
            _ => ScanState::Ground,
        };
        (byte == b'c').then_some(SidebandSignal::Reset)
    }

    fn collect(&mut self, kind: StringKind, byte: u8) {
        if self.overflow || kind == StringKind::Ignored {
            return;
        }
        let limit = match kind {
            StringKind::Osc if self.buf.starts_with(b"1337;File=") => MAX_WIRE_BYTES,
            StringKind::Apc if self.buf.first() == Some(&b'G') => MAX_WIRE_BYTES,
            StringKind::Dcs => MAX_WIRE_BYTES,
            _ => 4096,
        };
        if self.buf.len() == limit {
            self.overflow = true;
            self.buf.clear();
        } else {
            self.buf.push(byte);
        }
    }

    fn finish(&mut self, kind: StringKind) -> Option<SidebandSignal> {
        self.state = ScanState::Ground;
        if self.overflow {
            return None;
        }
        match kind {
            StringKind::Apc if self.buf.starts_with(b"G") => Some(SidebandSignal::Image(
                WireImage::Kitty(std::mem::take(&mut self.buf)),
            )),
            StringKind::Dcs => {
                let header = self
                    .buf
                    .iter()
                    .position(|byte| (0x40..=0x7e).contains(byte))?;
                (self.buf[header] == b'q').then(|| {
                    SidebandSignal::Image(WireImage::Sixel(std::mem::take(&mut self.buf), header))
                })
            }
            StringKind::Osc if self.buf.starts_with(b"1337;File=") => Some(SidebandSignal::Image(
                WireImage::Iterm(std::mem::take(&mut self.buf)),
            )),
            StringKind::Osc => {
                let text = std::str::from_utf8(&self.buf).ok()?;
                if let Some(rest) = text.strip_prefix("7;") {
                    return parse_osc7_path(rest).map(SidebandSignal::CwdChanged);
                }
                if let Some(rest) = text.strip_prefix("9;9;") {
                    return parse_osc7_path(rest).map(SidebandSignal::CwdChanged);
                }
                if let Some(rest) = text.strip_prefix("8;") {
                    let (_, uri) = rest.split_once(';')?;
                    return (!uri.is_empty()).then(|| SidebandSignal::Hyperlink(uri.to_owned()));
                }
                CommandMark::parse(text.strip_prefix("133;")?).map(SidebandSignal::Command)
            }
            _ => None,
        }
    }
}

/// Parse an OSC 7 URI (`file://hostname/path/to/dir` or raw `/path`) into a local path.
fn parse_osc7_path(uri: &str) -> Option<String> {
    let raw_path = if let Some(after_scheme) = uri.strip_prefix("file://") {
        // Strip hostname up to first '/'
        let slash_idx = after_scheme.find('/')?;
        &after_scheme[slash_idx..]
    } else if uri.starts_with('/') {
        uri
    } else {
        return None;
    };
    let decoded = percent_decode(raw_path);
    if decoded.is_empty() || decoded.chars().any(char::is_control) {
        return None;
    }
    Some(decoded)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
