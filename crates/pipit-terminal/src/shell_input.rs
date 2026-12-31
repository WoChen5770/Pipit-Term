//! Conservative Shell line tracking. Native completion and history navigation wait
//! for fresh echo; unknown editing invalidates the prompt. Replacements verify the grid.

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
    pub output_revision: u64,
    pub execution_revision: u64,
    pub prefix: String,
    pub suffix: String,
}

#[derive(Default)]
pub(crate) struct ShellInputTracker {
    line: Option<ShellInputContext>,
    invalid_prompt: Option<u64>,
    // Follow fragmented native redraws until a known replacement or prompt exit.
    native_edit: Option<NativeEdit>,
    revision: u64,
}

#[derive(Clone, Copy)]
struct NativeEdit {
    generation: u64,
    output_revision: u64,
    execution_revision: u64,
}

impl From<&ShellEcho> for NativeEdit {
    fn from(echo: &ShellEcho) -> Self {
        Self {
            generation: echo.generation,
            output_revision: echo.output_revision,
            execution_revision: echo.execution_revision,
        }
    }
}

impl ShellInputTracker {
    pub fn invalidate(&mut self, generation: Option<u64>) {
        if let Some(mut line) = self.line.take() {
            line.text.zeroize();
        }
        self.invalid_prompt = generation;
        self.native_edit = None;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn observe(&mut self, echo: Option<&ShellEcho>, data: &[u8]) {
        let Some(echo) = echo else {
            if self.native_edit.is_some() && (native_shell_edit(data) || tracked_edit(data)) {
                self.line = None;
                self.revision = self.revision.wrapping_add(1);
                return;
            }
            self.invalidate(
                self.line
                    .as_ref()
                    .map(|l| l.prompt_generation)
                    .or(self.native_edit.map(|pending| pending.generation)),
            );
            return;
        };
        if self.native_edit.is_none()
            && self
                .line
                .as_ref()
                .is_some_and(|line| line.prompt_generation != echo.generation)
        {
            self.invalidate(None);
        }
        self.synchronize(echo);
        if self.invalid_prompt == Some(echo.generation) {
            return;
        }
        if native_shell_edit(data) {
            self.invalidate(None);
            self.native_edit = Some(echo.into());
            return;
        }
        if self.native_edit.is_some() {
            // Keep waiting when the user types faster than the Shell can redraw.
            // Control sequences outside the supported line edits still revoke recovery.
            if tracked_edit(data) {
                self.line = None;
                self.native_edit = Some(echo.into());
                self.revision = self.revision.wrapping_add(1);
            } else {
                self.invalidate(Some(echo.generation));
            }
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

    fn synchronize(&mut self, echo: &ShellEcho) {
        if self
            .native_edit
            .is_some_and(|pending| pending.execution_revision != echo.execution_revision)
        {
            self.invalidate(Some(echo.generation));
            return;
        }
        if let Some(pending) = self.native_edit
            && pending.output_revision < echo.output_revision
            // A visible suffix may be a Shell's own ghost text rather than editable input.
            && echo.suffix.is_empty()
            && echo.prefix.len() <= 8192
            && !echo.prefix.chars().any(char::is_control)
        {
            if self.line.as_ref().is_none_or(|line| {
                line.prompt_generation != echo.generation
                    || line.text != echo.prefix
                    || line.cursor != echo.prefix.len()
            }) {
                self.revision = self.revision.wrapping_add(1);
                self.line = Some(ShellInputContext {
                    // Completion lists can redraw OSC 133 A/B without executing a command.
                    prompt_generation: echo.generation,
                    input_revision: self.revision,
                    text: echo.prefix.clone(),
                    cursor: echo.prefix.len(),
                });
            }
            self.native_edit = Some(echo.into());
        }
    }

    pub fn confirmed(&mut self, echo: &ShellEcho) -> Option<ShellInputContext> {
        self.synchronize(echo);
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
            self.native_edit = None;
        }
    }
}

fn native_shell_edit(data: &[u8]) -> bool {
    matches!(data, b"\t" | b"\x1b[A" | b"\x1b[B" | b"\x1bOA" | b"\x1bOB")
}

fn tracked_edit(data: &[u8]) -> bool {
    matches!(
        data,
        b"\x1b[D"
            | b"\x1bOD"
            | b"\x1b[C"
            | b"\x1bOC"
            | b"\x01"
            | b"\x1b[H"
            | b"\x1bOH"
            | b"\x05"
            | b"\x1b[F"
            | b"\x1bOF"
            | b"\x7f"
            | b"\x08"
            | b"\x1b[3~"
            | b"\x15"
            | b"\x0b"
    ) || std::str::from_utf8(
        data.strip_prefix(b"\x1b[200~")
            .and_then(|data| data.strip_suffix(b"\x1b[201~"))
            .unwrap_or(data),
    )
    .is_ok_and(|text| text.len() <= 8192 && !text.chars().any(char::is_control))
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
            output_revision: 0,
            execution_revision: 0,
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
    fn unknown_edits_password_and_new_prompts_invalidate_transactions() {
        for bytes in [b"\r".as_slice(), b"\x03", b"\x1b[1;5D"] {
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
    fn native_completion_and_history_wait_for_fresh_echo_then_resume_edits() {
        for key in [b"\t".as_slice(), b"\x1b[A", b"\x1b[B", b"\x1bOA", b"\x1bOB"] {
            let mut tracker = ShellInputTracker::default();
            tracker.observe(Some(&echo(1, "", "")), b"d");
            let before = tracker.confirmed(&echo(1, "d", "")).unwrap();
            tracker.observe(Some(&echo(1, "d", "")), key);
            assert!(tracker.confirmed(&echo(1, "d", "")).is_none());

            let mut completed = echo(1, "dlog", "");
            completed.output_revision = 1;
            let recovered = tracker.confirmed(&completed).unwrap();
            assert_eq!(recovered.text, "dlog");
            assert_eq!(recovered.cursor, 4);
            assert!(recovered.input_revision > before.input_revision);
            tracker.observe(Some(&completed), b"x");
            assert!(tracker.confirmed(&completed).is_none());
            completed.prefix.push('x');
            completed.output_revision = 2;
            assert_eq!(tracker.confirmed(&completed).unwrap().text, "dlogx");
        }
    }

    #[test]
    fn native_edits_recover_empty_and_unchanged_lines_and_fast_typing() {
        let mut tracker = ShellInputTracker::default();
        tracker.observe(Some(&echo(1, "", "")), b"\x1b[A");
        tracker.observe(Some(&echo(1, "", "")), b"dlog");
        assert!(tracker.confirmed(&echo(1, "", "")).is_none());
        let mut recalled = echo(1, "echo dlog", "");
        recalled.output_revision = 1;
        assert_eq!(tracker.confirmed(&recalled).unwrap().text, "echo dlog");

        tracker.observe(Some(&recalled), b"\t");
        assert!(tracker.confirmed(&recalled).is_none());
        assert!(tracker.confirmed(&echo(1, "echo dlog", "")).is_none());
        // A completion miss can emit only a bell, leaving the text unchanged.
        recalled.output_revision = 2;
        assert_eq!(tracker.confirmed(&recalled).unwrap().text, "echo dlog");
    }

    #[test]
    fn recovery_rejects_suffixes_execution_boundaries_and_unknown_edits() {
        for cancel in [None, Some(b"\x03".as_slice()), Some(b"\x1b[1;5D")] {
            let mut tracker = ShellInputTracker::default();
            tracker.observe(Some(&echo(1, "", "")), b"\t");
            let mut middle = echo(1, "d", "log");
            middle.output_revision = 1;
            assert!(tracker.confirmed(&middle).is_none());
            if let Some(cancel) = cancel {
                tracker.observe(Some(&middle), cancel);
            }
            let mut end = echo(1, "dlog", "");
            end.output_revision = 2;
            assert_eq!(tracker.confirmed(&end).is_some(), cancel.is_none());
        }

        let mut tracker = ShellInputTracker::default();
        tracker.observe(Some(&echo(1, "", "")), b"\t");
        let mut different_prompt = echo(2, "dlog", "");
        different_prompt.output_revision = 1;
        different_prompt.execution_revision = 1;
        assert!(tracker.confirmed(&different_prompt).is_none());
        tracker.observe(None, b"password");
        let mut stale_prompt = echo(1, "dlog", "");
        stale_prompt.output_revision = 2;
        assert!(tracker.confirmed(&stale_prompt).is_none());
    }

    #[test]
    fn native_completion_can_redraw_the_prompt_without_executing_a_command() {
        let mut tracker = ShellInputTracker::default();
        tracker.observe(Some(&echo(1, "", "")), b"dlog");
        let original = tracker.confirmed(&echo(1, "dlog", "")).unwrap();
        tracker.observe(Some(&echo(1, "dlog", "")), b"\t");
        let mut redrawn = echo(2, "dlog", "");
        redrawn.output_revision = 1;
        let recovered = tracker.confirmed(&redrawn).unwrap();
        assert_eq!(recovered.prompt_generation, 2);
        assert_eq!(recovered.text, original.text);
        assert!(recovered.input_revision > original.input_revision);
        assert!(tracker.confirmed(&echo(1, "dlog", "")).is_none());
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
