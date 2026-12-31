//! Conservative Shell line tracking. Unknown editing invalidates the whole prompt,
//! and every replacement is checked against the actual echoed terminal grid.

use std::ops::Range;
use zeroize::Zeroize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInputContext {
    pub prompt_generation: u64,
    pub input_revision: u64,
    pub text: String,
    /// UTF-8 byte offset; terminal columns and UTF-16 offsets never enter this API.
    pub cursor: usize,
}

impl Drop for ShellInputContext {
    fn drop(&mut self) {
        self.text.zeroize();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellEcho {
    pub generation: u64,
    pub prefix: String,
    pub suffix: String,
}

#[derive(Default)]
pub(crate) struct ShellInputTracker {
    line: Option<ShellInputContext>,
    invalid_prompt: Option<u64>,
    revision: u64,
}

impl ShellInputTracker {
    pub fn invalidate(&mut self, generation: Option<u64>) {
        if let Some(mut line) = self.line.take() {
            line.text.zeroize();
        }
        self.invalid_prompt = generation;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn observe(&mut self, echo: Option<&ShellEcho>, data: &[u8]) {
        let Some(echo) = echo else {
            self.invalidate(self.line.as_ref().map(|l| l.prompt_generation));
            return;
        };
        if self
            .line
            .as_ref()
            .is_some_and(|line| line.prompt_generation != echo.generation)
        {
            self.invalidate(None);
        }
        if self.invalid_prompt == Some(echo.generation) {
            return;
        }
        if self.line.is_none() {
            if !echo.prefix.is_empty() || !echo.suffix.is_empty() {
                self.invalidate(Some(echo.generation));
                return;
            }
            self.line = Some(ShellInputContext {
                prompt_generation: echo.generation,
                input_revision: self.revision,
                text: String::new(),
                cursor: 0,
            });
        }
        let line = self.line.as_mut().unwrap();
        let handled = match data {
            b"\x1b[D" | b"\x1bOD" => {
                line.cursor = line.text[..line.cursor]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i);
                true
            }
            b"\x1b[C" | b"\x1bOC" => {
                line.cursor += line.text[line.cursor..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8);
                true
            }
            b"\x01" | b"\x1b[H" | b"\x1bOH" => {
                line.cursor = 0;
                true
            }
            b"\x05" | b"\x1b[F" | b"\x1bOF" => {
                line.cursor = line.text.len();
                true
            }
            b"\x7f" | b"\x08" => {
                let start = line.text[..line.cursor]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i);
                line.text.replace_range(start..line.cursor, "");
                line.cursor = start;
                true
            }
            b"\x1b[3~" => {
                let end = line.cursor
                    + line.text[line.cursor..]
                        .chars()
                        .next()
                        .map_or(0, char::len_utf8);
                line.text.replace_range(line.cursor..end, "");
                true
            }
            b"\x15" => {
                line.text.replace_range(..line.cursor, "");
                line.cursor = 0;
                true
            }
            b"\x0b" => {
                line.text.truncate(line.cursor);
                true
            }
            _ => {
                let data = data
                    .strip_prefix(b"\x1b[200~")
                    .and_then(|data| data.strip_suffix(b"\x1b[201~"))
                    .unwrap_or(data);
                if let Ok(text) = std::str::from_utf8(data)
                    && !text.chars().any(char::is_control)
                    && line.text.len() + text.len() <= 8192
                {
                    line.text.insert_str(line.cursor, text);
                    line.cursor += text.len();
                    true
                } else {
                    false
                }
            }
        };
        if handled {
            self.revision = self.revision.wrapping_add(1);
            line.input_revision = self.revision;
        } else {
            self.invalidate(Some(echo.generation));
        }
    }

    pub fn confirmed(&self, echo: &ShellEcho) -> Option<ShellInputContext> {
        let line = self.line.as_ref()?;
        (line.prompt_generation == echo.generation
            && self.invalid_prompt != Some(echo.generation)
            && line.text[..line.cursor] == echo.prefix
            && line.text[line.cursor..].trim_end_matches(' ') == echo.suffix)
            .then(|| line.clone())
    }

    pub fn replaced(
        &mut self,
        context: &ShellInputContext,
        range: Range<usize>,
        replacement: &str,
    ) {
        self.replaced_with_cursor_left(context, range, replacement, 0);
    }

    pub fn replaced_with_cursor_left(
        &mut self,
        context: &ShellInputContext,
        range: Range<usize>,
        replacement: &str,
        cursor_left: usize,
    ) {
        if let Some(line) = &mut self.line
            && line == context
        {
            line.text.replace_range(range.clone(), replacement);
            line.cursor = range.start + replacement.len();
            for _ in 0..cursor_left {
                line.cursor = line.text[..line.cursor]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i);
            }
            self.revision = self.revision.wrapping_add(1);
            line.input_revision = self.revision;
        }
    }
}

impl Drop for ShellInputTracker {
    fn drop(&mut self) {
        self.invalidate(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn echo(generation: u64, prefix: &str, suffix: &str) -> ShellEcho {
        ShellEcho {
            generation,
            prefix: prefix.into(),
            suffix: suffix.into(),
        }
    }

    #[test]
    fn waits_for_echo_and_preserves_prefix_suffix_and_cursor_edits() {
        let mut tracker = ShellInputTracker::default();
        tracker.observe(Some(&echo(1, "", "")), "中文 sout tail".as_bytes());
        assert!(tracker.confirmed(&echo(1, "", "")).is_none());
        let all = echo(1, "中文 sout tail", "");
        for _ in 0..5 {
            tracker.observe(Some(&all), b"\x1b[D");
        }
        let context = tracker.confirmed(&echo(1, "中文 sout", " tail")).unwrap();
        tracker.replaced(
            &context,
            "中文 ".len()..context.cursor,
            "System.out.println()",
        );
        assert!(tracker.confirmed(&echo(1, "中文 sout", " tail")).is_none());
        let expanded = tracker
            .confirmed(&echo(1, "中文 System.out.println()", " tail"))
            .unwrap();
        assert_eq!(expanded.text, "中文 System.out.println() tail");
        assert!(expanded.input_revision > context.input_revision);
    }

    #[test]
    fn unknown_completion_history_password_and_new_prompts_invalidate_transactions() {
        for bytes in [b"\t".as_slice(), b"\x1b[A", b"\r", b"\x03", b"\x1b[1;5D"] {
            let mut tracker = ShellInputTracker::default();
            tracker.observe(Some(&echo(1, "", "")), b"sout");
            tracker.observe(Some(&echo(1, "sout", "")), bytes);
            tracker.observe(Some(&echo(1, "", "")), b"sout");
            assert!(tracker.confirmed(&echo(1, "sout", "")).is_none());
            tracker.observe(Some(&echo(2, "", "")), b"sout");
            assert!(tracker.confirmed(&echo(1, "sout", "")).is_none());
            assert!(tracker.confirmed(&echo(2, "sout", "")).is_some());
        }
    }
    #[test]
    fn replaced_with_cursor_left_tracks_unicode_cursor_position() {
        let mut tracker = ShellInputTracker::default();
        tracker.observe(Some(&echo(1, "", "")), b"gr");
        let context = tracker.confirmed(&echo(1, "gr", "")).unwrap();
        // "grep error 中文" with suffix " 中文" (3 chars: space, 中, 文)
        tracker.replaced_with_cursor_left(&context, 0..2, "grep error 中文", 3);
        let after = tracker.confirmed(&echo(1, "grep error", " 中文")).unwrap();
        assert_eq!(after.text, "grep error 中文");
        assert_eq!(after.cursor, "grep error".len());
        assert!(after.input_revision > context.input_revision);

        // Zero cursor_left behaves identically to replaced()
        tracker.replaced_with_cursor_left(&after, 0..after.cursor, "ls", 0);
        let end = tracker.confirmed(&echo(1, "ls", " 中文")).unwrap();
        assert_eq!(end.text, "ls 中文");
        assert_eq!(end.cursor, 2);
    }
}
