use pipit_core::OptionAsMeta;

use crate::snapshot::TerminalModes;

/// Modifier keys held during keyboard or mouse input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
    pub left_alt: bool,
}

/// Logical key codes translatable to terminal byte sequences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

/// Encode a logical keystroke into VT/xterm bytes honoring application cursor mode and `OptionAsMeta`.
pub fn encode_key(
    key: &KeyCode,
    mods: Modifiers,
    modes: TerminalModes,
    option_as_meta: OptionAsMeta,
) -> Option<Vec<u8>> {
    // Super/Command shortcuts are handled at the workspace/app layer, never sent raw to PTY.
    if mods.super_key {
        return None;
    }

    let alt_is_meta = mods.alt
        && match option_as_meta {
            OptionAsMeta::None => false,
            OptionAsMeta::LeftOnly => mods.left_alt,
            OptionAsMeta::Both => true,
        };

    let modifier_param = xterm_modifier_param(mods.shift, alt_is_meta, mods.ctrl);

    match key {
        KeyCode::Enter => {
            if alt_is_meta {
                Some(vec![0x1b, b'\r'])
            } else {
                Some(vec![b'\r'])
            }
        }
        KeyCode::Tab => {
            if mods.shift {
                Some(b"\x1b[Z".to_vec())
            } else {
                Some(vec![b'\t'])
            }
        }
        KeyCode::Backspace => {
            if alt_is_meta {
                Some(vec![0x1b, 0x7f])
            } else if mods.ctrl {
                Some(vec![0x08])
            } else {
                Some(vec![0x7f])
            }
        }
        KeyCode::Escape => Some(vec![0x1b]),
        KeyCode::Up => Some(encode_cursor_key('A', modifier_param, modes.app_cursor)),
        KeyCode::Down => Some(encode_cursor_key('B', modifier_param, modes.app_cursor)),
        KeyCode::Right => Some(encode_cursor_key('C', modifier_param, modes.app_cursor)),
        KeyCode::Left => Some(encode_cursor_key('D', modifier_param, modes.app_cursor)),
        KeyCode::Home => Some(encode_cursor_key('H', modifier_param, modes.app_cursor)),
        KeyCode::End => Some(encode_cursor_key('F', modifier_param, modes.app_cursor)),
        KeyCode::Insert => Some(encode_tilde_key(2, modifier_param)),
        KeyCode::Delete => Some(encode_tilde_key(3, modifier_param)),
        KeyCode::PageUp => Some(encode_tilde_key(5, modifier_param)),
        KeyCode::PageDown => Some(encode_tilde_key(6, modifier_param)),
        KeyCode::F(n) => encode_function_key(*n, modifier_param),
        KeyCode::Char(ch) => {
            let mut out = Vec::new();
            if alt_is_meta {
                out.push(0x1b);
            }
            if mods.ctrl
                && let Some(ctrl_byte) = encode_ctrl_char(*ch)
            {
                out.push(ctrl_byte);
                return Some(out);
            }
            let mut buf = [0_u8; 4];
            let s = ch.encode_utf8(&mut buf);
            out.extend_from_slice(s.as_bytes());
            Some(out)
        }
    }
}

/// Encode pasted UTF-8 text, wrapping in bracketed paste markers when `?2004h` is active.
pub fn encode_paste(text: &str, modes: TerminalModes) -> Vec<u8> {
    if modes.bracketed_paste {
        let mut out = Vec::with_capacity(text.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        // Repeatedly strip 7-bit and 8-bit end-of-bracketed-paste escapes until fixed point
        // so nested payloads like "\x1b[\x1b[201~201~" cannot reconstruct "\x1b[201~".
        let mut sanitized = text.to_owned();
        while sanitized.contains("\x1b[201~") || sanitized.contains("\u{9b}201~") {
            sanitized = sanitized.replace("\x1b[201~", "").replace("\u{9b}201~", "");
        }
        out.extend_from_slice(sanitized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.as_bytes().to_vec()
    }
}

/// Mouse button identifiers for terminal mouse reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    None,
}

/// Mouse event action for terminal mouse reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// Encode mouse event into SGR 1006 (`\x1b[<Cb;Cx;CyM/m`) or normal X10/VT200 sequence.
///
/// `col` and `row` are 0-based viewport coordinates.
pub fn encode_mouse(
    button: MouseButton,
    action: MouseAction,
    col: usize,
    row: usize,
    mods: Modifiers,
    modes: TerminalModes,
) -> Option<Vec<u8>> {
    if !modes.mouse_reporting_active() {
        return None;
    }
    if matches!(action, MouseAction::Motion) && !(modes.mouse_drag || modes.mouse_motion) {
        return None;
    }

    let mut cb: u8 = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::None => 3,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
    };

    if matches!(action, MouseAction::Motion) {
        cb |= 32;
    }
    if mods.shift {
        cb |= 4;
    }
    if mods.alt {
        cb |= 8;
    }
    if mods.ctrl {
        cb |= 16;
    }

    let cx = col + 1;
    let cy = row + 1;

    if modes.sgr_mouse {
        let suffix = match action {
            MouseAction::Release => 'm',
            MouseAction::Press | MouseAction::Motion => 'M',
        };
        Some(format!("\x1b[<{cb};{cx};{cy}{suffix}").into_bytes())
    } else {
        // Legacy X10/VT200 reporting (clamped to 223).
        let enc_cb = if matches!(action, MouseAction::Release) {
            3 + 32
        } else {
            cb.saturating_add(32)
        };
        let enc_x = (cx.min(223) as u8).saturating_add(32);
        let enc_y = (cy.min(223) as u8).saturating_add(32);
        Some(vec![0x1b, b'[', b'M', enc_cb, enc_x, enc_y])
    }
}

fn xterm_modifier_param(shift: bool, alt: bool, ctrl: bool) -> u8 {
    let mut m = 1_u8;
    if shift {
        m += 1;
    }
    if alt {
        m += 2;
    }
    if ctrl {
        m += 4;
    }
    m
}

fn encode_cursor_key(code: char, modifier: u8, app_cursor: bool) -> Vec<u8> {
    if modifier > 1 {
        format!("\x1b[1;{modifier}{code}").into_bytes()
    } else if app_cursor {
        format!("\x1bO{code}").into_bytes()
    } else {
        format!("\x1b[{code}").into_bytes()
    }
}

fn encode_tilde_key(num: u8, modifier: u8) -> Vec<u8> {
    if modifier > 1 {
        format!("\x1b[{num};{modifier}~").into_bytes()
    } else {
        format!("\x1b[{num}~").into_bytes()
    }
}

fn encode_function_key(n: u8, modifier: u8) -> Option<Vec<u8>> {
    match n {
        1 => Some(encode_ss3_or_csi('P', modifier)),
        2 => Some(encode_ss3_or_csi('Q', modifier)),
        3 => Some(encode_ss3_or_csi('R', modifier)),
        4 => Some(encode_ss3_or_csi('S', modifier)),
        5 => Some(encode_tilde_key(15, modifier)),
        6 => Some(encode_tilde_key(17, modifier)),
        7 => Some(encode_tilde_key(18, modifier)),
        8 => Some(encode_tilde_key(19, modifier)),
        9 => Some(encode_tilde_key(20, modifier)),
        10 => Some(encode_tilde_key(21, modifier)),
        11 => Some(encode_tilde_key(23, modifier)),
        12 => Some(encode_tilde_key(24, modifier)),
        _ => None,
    }
}

fn encode_ss3_or_csi(code: char, modifier: u8) -> Vec<u8> {
    if modifier > 1 {
        format!("\x1b[1;{modifier}{code}").into_bytes()
    } else {
        format!("\x1bO{code}").into_bytes()
    }
}

fn encode_ctrl_char(ch: char) -> Option<u8> {
    match ch {
        '@' | ' ' | '2' => Some(0x00),
        'a'..='z' => Some((ch as u8) - b'a' + 1),
        'A'..='Z' => Some((ch as u8) - b'A' + 1),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '7' | '/' => Some(0x1f),
        '?' | '8' => Some(0x7f),
        _ => None,
    }
}
