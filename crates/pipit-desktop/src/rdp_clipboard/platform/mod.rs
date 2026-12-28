//! Platform-specific native OS clipboard adapters (text, PNG/DIB images, and file lists).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::rdp_clipboard::bridge::RdpClipboardBridge;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(all(unix, not(target_os = "macos")))]
pub mod linux;

/// Construct the default OS clipboard bridge for the current compilation target.
pub fn create_default_bridge() -> Arc<dyn RdpClipboardBridge> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos::MacOsClipboardBridge::new())
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(windows::WindowsClipboardBridge::new())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Arc::new(linux::LinuxClipboardBridge::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", unix)))]
    {
        crate::rdp_clipboard::bridge::MockClipboardBridge::new()
    }
}

/// Format local absolute paths as an RFC 2483 `text/uri-list` payload (`file://` URIs separated
/// by CRLF `\r\n`). Shared across Linux and cross-platform unit tests.
pub fn format_uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        let raw = path.to_string_lossy();
        out.push_str("file://");
        percent_encode_path(&raw, &mut out);
        out.push_str("\r\n");
    }
    out
}

/// Parse an RFC 2483 `text/uri-list` payload into local POSIX file paths.
///
/// Ignores comment lines (`#`) and blank lines, accepts `file:///` and `file://localhost/`,
/// rejects non-local hosts or invalid percent-encoding, and rejects embedded NUL bytes.
pub fn parse_uri_list(input: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("file://") else {
            continue;
        };
        let path_part = if rest.starts_with('/') {
            rest
        } else if let Some(after_host) = rest.strip_prefix("localhost/") {
            // Re-include the leading '/'.
            &rest["localhost".len()..("localhost".len() + 1 + after_host.len())]
        } else {
            // Reject remote host authorities (e.g. file://evil-host/share/file).
            continue;
        };
        let Some(decoded_bytes) = percent_decode(path_part) else {
            continue;
        };
        if decoded_bytes.is_empty() || decoded_bytes.contains(&0) {
            continue;
        }
        let Ok(decoded_str) = String::from_utf8(decoded_bytes) else {
            continue;
        };
        let p = Path::new(&decoded_str);
        if p.as_os_str().is_empty() || !decoded_str.starts_with('/') {
            continue;
        }
        out.push(p.to_path_buf());
    }
    out
}

fn percent_encode_path(input: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in input.as_bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/');
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
}

fn percent_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_list_roundtrips_spaces_unicode_and_reserved_chars() {
        let paths = vec![
            PathBuf::from("/tmp/simple.txt"),
            PathBuf::from("/home/user/My Documents/测试 文件 #1%.pdf"),
            PathBuf::from("/var/folders/dir name/sub"),
        ];
        let encoded = format_uri_list(&paths);
        assert!(encoded.contains("file:///home/user/My%20Documents/"));
        assert!(encoded.contains("%231%25.pdf\r\n"));

        let decoded = parse_uri_list(&encoded);
        assert_eq!(decoded, paths);
    }

    #[test]
    fn parse_uri_list_ignores_comments_handles_localhost_and_rejects_bad_entries() {
        let input = "\
# comment line\r\n\
\r\n\
file://localhost/tmp/ok.txt\n\
file://remote-server/share/evil.txt\n\
https://example.com/not-a-file\n\
file:///tmp/bad%ZZ.txt\n\
file:///tmp/nul%00.txt\n\
file:///tmp/good%20name.txt\r\n";

        let parsed = parse_uri_list(input);
        assert_eq!(
            parsed,
            vec![
                PathBuf::from("/tmp/ok.txt"),
                PathBuf::from("/tmp/good name.txt"),
            ]
        );
    }
}
