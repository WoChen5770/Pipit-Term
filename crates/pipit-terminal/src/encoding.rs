use encoding_rs::{CoderResult, Decoder, Encoding, GB18030, GBK, SHIFT_JIS, UTF_8};
use pipit_core::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum TerminalEncoding {
    #[default]
    Utf8,
    Gbk,
    Gb18030,
    ShiftJis,
    Latin1,
}

impl TerminalEncoding {
    pub const ALL: [Self; 5] = [
        Self::Utf8,
        Self::Gbk,
        Self::Gb18030,
        Self::ShiftJis,
        Self::Latin1,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Gbk => "GBK",
            Self::Gb18030 => "GB18030",
            Self::ShiftJis => "Shift-JIS",
            Self::Latin1 => "ISO-8859-1",
        }
    }

    pub(crate) fn from_index(index: u8) -> Self {
        Self::ALL
            .get(usize::from(index))
            .copied()
            .unwrap_or_default()
    }

    fn codec(self) -> Option<&'static Encoding> {
        match self {
            Self::Utf8 => Some(UTF_8),
            Self::Gbk => Some(GBK),
            Self::Gb18030 => Some(GB18030),
            Self::ShiftJis => Some(SHIFT_JIS),
            Self::Latin1 => None,
        }
    }

    pub fn encode(self, text: &str) -> CoreResult<Vec<u8>> {
        let failed = || {
            CoreError::Transport(format!(
                "input contains characters unavailable in {}",
                self.label()
            ))
        };
        if let Some(codec) = self.codec() {
            let (bytes, _, errors) = codec.encode(text);
            if errors {
                return Err(failed());
            }
            Ok(bytes.into_owned())
        } else {
            text.chars()
                .map(|character| u8::try_from(u32::from(character)).map_err(|_| failed()))
                .collect()
        }
    }
}

pub(crate) struct SessionDecoder {
    encoding: TerminalEncoding,
    decoder: Option<Decoder>,
}

impl Default for SessionDecoder {
    fn default() -> Self {
        Self::new(TerminalEncoding::Utf8)
    }
}

impl SessionDecoder {
    fn new(encoding: TerminalEncoding) -> Self {
        Self {
            encoding,
            decoder: encoding
                .codec()
                .map(Encoding::new_decoder_without_bom_handling),
        }
    }

    pub fn decode(&mut self, encoding: TerminalEncoding, bytes: &[u8], last: bool) -> Vec<u8> {
        let mut output = Vec::with_capacity(bytes.len());
        if encoding != self.encoding {
            output.extend(self.decode_current(&[], true));
            *self = Self::new(encoding);
        }
        output.extend(self.decode_current(bytes, last));
        output
    }

    fn decode_current(&mut self, bytes: &[u8], last: bool) -> Vec<u8> {
        let Some(decoder) = self.decoder.as_mut() else {
            return bytes
                .iter()
                .map(|&byte| char::from(byte))
                .collect::<String>()
                .into_bytes();
        };
        let mut output = Vec::with_capacity(bytes.len());
        let mut read_total = 0;
        loop {
            let mut buffer = [0; 8192];
            let (result, read, written, _) =
                decoder.decode_to_utf8(&bytes[read_total..], &mut buffer, last);
            read_total += read;
            output.extend_from_slice(&buffer[..written]);
            if result == CoderResult::InputEmpty {
                break;
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_encodings_round_trip_across_every_byte_boundary() {
        for (encoding, text) in [
            (TerminalEncoding::Utf8, "中文 😀"),
            (TerminalEncoding::Gbk, "中文"),
            (TerminalEncoding::Gb18030, "中文 😀"),
            (TerminalEncoding::ShiftJis, "日本語"),
            (TerminalEncoding::Latin1, "café £"),
        ] {
            let bytes = encoding.encode(text).unwrap();
            for split in 0..=bytes.len() {
                let mut decoder = SessionDecoder::new(encoding);
                let mut decoded = decoder.decode(encoding, &bytes[..split], false);
                decoded.extend(decoder.decode(encoding, &bytes[split..], true));
                assert_eq!(
                    String::from_utf8(decoded).unwrap(),
                    text,
                    "{} split {split}",
                    encoding.label()
                );
            }
        }
    }

    #[test]
    fn encoding_switch_flushes_a_partial_character_and_input_never_silently_substitutes() {
        let mut decoder = SessionDecoder::default();
        assert!(
            decoder
                .decode(TerminalEncoding::Utf8, &[0xe4], false)
                .is_empty()
        );
        let chinese = TerminalEncoding::Gbk.encode("中文").unwrap();
        assert_eq!(
            String::from_utf8(decoder.decode(TerminalEncoding::Gbk, &chinese, true)).unwrap(),
            "�中文"
        );
        assert!(TerminalEncoding::Latin1.encode("中文").is_err());
        assert!(TerminalEncoding::Gbk.encode("😀").is_err());
        let mut latin1 = SessionDecoder::new(TerminalEncoding::Latin1);
        assert_eq!(
            String::from_utf8(latin1.decode(TerminalEncoding::Latin1, &[0x80, 0xa3], true))
                .unwrap(),
            "\u{80}£"
        );
    }
}
