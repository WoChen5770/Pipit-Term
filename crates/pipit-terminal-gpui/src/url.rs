use std::net::Ipv4Addr;
use std::sync::OnceLock;

use pipit_terminal::RenderSnapshot;
use regex::Regex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    Web(String),
    Path(String),
    Ipv4(Ipv4Addr),
}

impl LinkTarget {
    pub fn clipboard_text(&self) -> String {
        match self {
            Self::Web(url) | Self::Path(url) => url.clone(),
            Self::Ipv4(ip) => ip.to_string(),
        }
    }

    pub fn sftp_directory(&self) -> Option<&str> {
        let Self::Path(path) = self else {
            return None;
        };
        if !path.starts_with('/') {
            return None;
        }
        if path.ends_with('/') {
            return Some(path);
        }
        let (parent, _) = path.rsplit_once('/')?;
        Some(if parent.is_empty() { "/" } else { parent })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoveredLink {
    pub row: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub target: LinkTarget,
}

fn action_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r#"(?P<web>https?://[^\s<>"'\x60\)\]\}]+)|(?P<path>(?:/|[A-Za-z]:[\\/])[^\s<>"'\x60()\[\]{}]+)|(?P<ip>(?:[0-9]{1,3}\.){3}[0-9]{1,3})"#)
            .expect("valid action link pattern")
    })
}

fn is_web_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://")) && !url.contains(char::is_control)
}

/// Resolve a supported OSC 8 hyperlink or an address visible at a terminal column.
pub fn link_at(snapshot: &RenderSnapshot, row: usize, col: usize) -> Option<HoveredLink> {
    let cells = snapshot.cells.get(row)?;
    let cell = cells.get(col)?;
    if let Some(uri) = &cell.hyperlink
        && is_web_url(uri)
    {
        let start_col = (0..col)
            .rev()
            .take_while(|&index| cells[index].hyperlink.as_deref() == Some(uri))
            .last()
            .unwrap_or(col);
        let end_col = (col + 1..cells.len())
            .take_while(|&index| cells[index].hyperlink.as_deref() == Some(uri))
            .last()
            .unwrap_or(col);
        return Some(HoveredLink {
            row,
            start_col,
            end_col,
            target: LinkTarget::Web(uri.clone()),
        });
    }

    let mut row_text = String::with_capacity(cells.len());
    let mut byte_to_col = Vec::with_capacity(cells.len());
    for (index, cell) in cells.iter().enumerate() {
        if cell.flags.wide_char_spacer {
            continue;
        }
        let start = row_text.len();
        row_text.push(cell.c);
        row_text.extend(cell.zerowidth.iter());
        byte_to_col.resize(byte_to_col.len() + row_text.len() - start, index);
    }

    for captures in action_pattern().captures_iter(&row_text) {
        let span = captures.get(0)?;
        let start_col = byte_to_col[span.start()];
        let value = span.as_str().trim_end_matches([',', ';', '.', ':']);
        if value.is_empty() {
            continue;
        }
        let end = span.start() + value.len();
        let last_col = byte_to_col[end - 1];
        let end_col = last_col + usize::from(cells[last_col].flags.wide_char);
        if col < start_col || col > end_col {
            continue;
        }
        let preceding = row_text[..span.start()].chars().next_back();
        let following = row_text[span.end()..].chars().next();
        let target = if captures.name("web").is_some() && is_web_url(value) {
            LinkTarget::Web(value.to_owned())
        } else if captures.name("path").is_some()
            && preceding.is_none_or(|ch| {
                ch.is_whitespace() || matches!(ch, '(' | '[' | '{' | '=' | '\'' | '"' | ':')
            })
        {
            LinkTarget::Path(value.to_owned())
        } else if captures.name("ip").is_some()
            && preceding.is_none_or(|ch| !ch.is_alphanumeric() && ch != '.')
            && following.is_none_or(|ch| !ch.is_alphanumeric() && ch != '.')
        {
            LinkTarget::Ipv4(value.parse().ok()?)
        } else {
            continue;
        };
        return Some(HoveredLink {
            row,
            start_col,
            end_col,
            target,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use pipit_core::{TerminalPalette, TerminalSize};
    use pipit_terminal::TerminalEngine;

    use super::*;

    #[test]
    fn resolves_a_wide_path_to_its_remote_directory_and_recognizes_only_valid_ipv4() {
        let engine = TerminalEngine::new(TerminalSize::new(80, 3), 10, TerminalPalette::default());
        let text = "中 /var/log/消息 192.0.2.10 / https://example.invalid/192.0.2.11\r\n256.1.1.1 x192.0.2.12 relative/path";
        engine.feed_bytes(text.as_bytes());
        let snap = engine.snapshot(true);
        assert_eq!(
            link_at(&snap, 0, 14).unwrap().target.sftp_directory(),
            Some("/var/log")
        );
        assert_eq!(
            link_at(&snap, 0, 20).unwrap().target,
            LinkTarget::Ipv4(Ipv4Addr::new(192, 0, 2, 10))
        );
        assert!(matches!(
            link_at(&snap, 0, 39).unwrap().target,
            LinkTarget::Web(_)
        ));
        assert!(link_at(&snap, 1, 5).is_none());
        assert!(link_at(&snap, 1, 14).is_none());
        assert!(link_at(&snap, 1, 30).is_none());
    }
}
