use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::Path;

use gpui_kit::Image;
use pipit_terminal::RenderSnapshot;
use tempfile::TempDir;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy)]
pub(crate) enum Shell {
    Posix,
    PowerShell,
    CommandPrompt,
}

impl Shell {
    pub fn from_program(program: &str) -> Option<Self> {
        let name = Path::new(program)
            .file_stem()?
            .to_str()?
            .to_ascii_lowercase();
        match name.as_str() {
            "bash" | "zsh" | "sh" | "dash" | "fish" | "ksh" => Some(Self::Posix),
            "powershell" | "pwsh" => Some(Self::PowerShell),
            "cmd" => Some(Self::CommandPrompt),
            _ => None,
        }
    }

    fn has_prompt(self, text: &str) -> bool {
        match self {
            Self::Posix => ["$ ", "# ", "% ", "> ", "❯ ", "➜ "]
                .iter()
                .any(|suffix| text.ends_with(suffix)),
            Self::PowerShell => text.starts_with("PS ") && text.ends_with("> "),
            Self::CommandPrompt => text.ends_with('>') && text.contains(":\\"),
        }
    }

    fn quote(self, path: &str) -> Option<String> {
        if path.contains(['\r', '\n', '\0']) {
            return None;
        }
        match self {
            Self::Posix => Some(format!("'{}'", path.replace('\'', "'\\''"))),
            Self::PowerShell => Some(format!("'{}'", path.replace('\'', "''"))),
            Self::CommandPrompt if !path.contains(['%', '!', '"']) => Some(format!("\"{path}\"")),
            Self::CommandPrompt => None,
        }
    }
}

pub(crate) fn image_as_shell_path(
    directory: &mut Option<TempDir>,
    image: &Image,
    shell: Shell,
) -> io::Result<String> {
    if directory.is_none() {
        *directory = Some(
            tempfile::Builder::new()
                .prefix("pipit-clipboard-")
                .tempdir()?,
        );
    }
    let directory = directory.as_ref().expect("image directory created above");
    let mut destination = tempfile::Builder::new()
        .prefix("image-")
        .suffix(&format!(".{}", image.format.extension()))
        .tempfile_in(directory.path())?;
    let argument = destination
        .path()
        .to_str()
        .and_then(|path| shell.quote(path))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "clipboard path cannot be quoted by this shell",
            )
        })?;
    destination.write_all(&image.bytes)?;
    destination.keep()?;
    Ok(argument)
}

struct LineEdit {
    prompt: String,
    typed: String,
}

#[derive(Default)]
pub(crate) struct CommandHistory {
    edit: Option<LineEdit>,
    recent: VecDeque<String>,
    ignored_line: bool,
}

impl CommandHistory {
    pub fn text(&mut self, text: &str, screen: &RenderSnapshot, shell: Shell) {
        if self.ignored_line || text.is_empty() {
            return;
        }
        if text.chars().any(char::is_control) {
            self.invalidate();
            return;
        }
        if self.edit.is_none() {
            let Some(prompt) = cursor_prefix(screen).filter(|prompt| shell.has_prompt(prompt))
            else {
                self.invalidate();
                return;
            };
            self.edit = Some(LineEdit {
                prompt,
                typed: String::new(),
            });
        }
        let Some(edit) = self.edit.as_mut() else {
            return;
        };
        if edit.typed.len() + text.len() <= 4096 {
            edit.typed.push_str(text);
        } else {
            self.invalidate();
        }
    }

    pub fn submit(&mut self, screen: &RenderSnapshot) {
        self.ignored_line = false;
        let Some(edit) = self.edit.take() else {
            return;
        };
        if edit.typed.trim().is_empty() || !matches_echo(screen, &edit) {
            return;
        }
        self.recent.retain(|command| command != &edit.typed);
        self.recent.push_front(edit.typed);
        self.recent.truncate(100);
    }

    pub fn backspace(&mut self) {
        if let Some(edit) = self.edit.as_mut()
            && let Some((index, _)) = edit.typed.grapheme_indices(true).next_back()
        {
            edit.typed.truncate(index);
        }
    }

    pub fn invalidate(&mut self) {
        self.edit = None;
        self.ignored_line = true;
    }

    pub fn reset_line(&mut self) {
        self.edit = None;
        self.ignored_line = false;
    }

    pub fn suggestion(&self, screen: &RenderSnapshot) -> Option<&str> {
        let edit = self.edit.as_ref()?;
        if edit.typed.is_empty() || !matches_echo(screen, edit) {
            return None;
        }
        self.recent
            .iter()
            .filter_map(|command| command.strip_prefix(&edit.typed))
            .find(|suffix| !suffix.is_empty())
    }

    pub fn accept(&mut self, suffix: &str) {
        if let Some(edit) = self.edit.as_mut() {
            edit.typed.push_str(suffix);
        }
    }
}

fn matches_echo(screen: &RenderSnapshot, edit: &LineEdit) -> bool {
    cursor_prefix(screen).is_some_and(|text| text.strip_prefix(&edit.prompt) == Some(&edit.typed))
}

fn cursor_prefix(screen: &RenderSnapshot) -> Option<String> {
    if screen.modes.alt_screen || screen.display_offset != 0 || !screen.cursor.visible {
        return None;
    }
    let row = screen.cells.get(screen.cursor.row)?;
    let prefix = row.get(..screen.cursor.col)?;
    let tail = row.get(screen.cursor.col..)?;
    // An editor cursor in the middle of a line is not a safe completion anchor.
    if tail
        .iter()
        .any(|cell| cell.c != ' ' && !cell.flags.wide_char_spacer)
    {
        return None;
    }
    Some(
        prefix
            .iter()
            .filter(|cell| !cell.flags.wide_char_spacer)
            .flat_map(|cell| std::iter::once(cell.c).chain(cell.zerowidth.iter().copied()))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use pipit_core::{TerminalPalette, TerminalSize};
    use pipit_terminal::TerminalEngine;

    use super::{CommandHistory, Shell, image_as_shell_path};

    #[test]
    fn completion_uses_an_echoed_local_command_and_stops_in_alt_screen() {
        let engine = TerminalEngine::new(TerminalSize::new(80, 10), 10, TerminalPalette::default());
        let mut history = CommandHistory::default();
        engine.feed_bytes(b"shell$ ");
        let command = "printf hello";
        history.text(command, &engine.snapshot(true), Shell::Posix);
        engine.feed_bytes(command.as_bytes());
        history.submit(&engine.snapshot(true));
        engine.feed_bytes(b"\r\nshell$ ");
        history.text("pri", &engine.snapshot(true), Shell::Posix);
        engine.feed_bytes(b"pri");
        assert_eq!(
            history.suggestion(&engine.snapshot(true)),
            Some("ntf hello")
        );
        engine.feed_bytes(b"\x1b[?1049h");
        assert_eq!(history.suggestion(&engine.snapshot(true)), None);
    }

    #[test]
    fn shell_arguments_preserve_spaces_and_quote_characters() {
        assert_eq!(
            Shell::Posix.quote("/tmp/a 'b"),
            Some("'/tmp/a '\\''b'".to_owned())
        );
        assert_eq!(
            Shell::PowerShell.quote("C:\\a b'o.png"),
            Some("'C:\\a b''o.png'".to_owned())
        );
        assert_eq!(Shell::CommandPrompt.quote("C:\\%temp%\\a.png"), None);
        assert_eq!(Shell::Posix.quote("/tmp/a\nrm"), None);
    }

    #[test]
    fn pasted_images_use_unique_session_owned_files() {
        let bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        let image = gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, bytes.clone());
        let mut storage = None;
        let first = image_as_shell_path(&mut storage, &image, Shell::Posix).unwrap();
        let second = image_as_shell_path(&mut storage, &image, Shell::Posix).unwrap();
        assert_ne!(first, second);
        let directory = storage.as_ref().unwrap().path().to_path_buf();
        let entries: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(entries.len(), 2);
        for entry in entries {
            assert_eq!(entry.path().extension().unwrap(), "png");
            assert_eq!(std::fs::read(entry.path()).unwrap(), bytes);
        }
        drop(storage);
        assert!(!directory.exists());
    }
}
