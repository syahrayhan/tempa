//! Translation of GUI key names into the bytes a terminal sends.

/// Modifier keys held while a key is pressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    /// Control.
    pub ctrl: bool,
    /// Alt / Option.
    pub alt: bool,
    /// Shift.
    pub shift: bool,
    /// Command / Super. Terminals have no encoding for it, so key presses
    /// with it set are left to the GUI (see [`encode_key`]).
    pub cmd: bool,
}

/// Encodes a key press as the bytes to write to the terminal.
///
/// `key` is a GUI key name: `"enter"`, `"backspace"`, `"tab"`, `"escape"`,
/// `"space"`, `"up"`, `"down"`, `"left"`, `"right"`, `"home"`, `"end"`,
/// `"pageup"`, `"pagedown"`, `"insert"`, `"delete"`, `"f1"` to `"f12"`, or a
/// single character (already shifted, e.g. `"A"` for shift+a). Named keys are
/// matched case-insensitively.
///
/// Ctrl with a letter or one of `@ [ \ ] ^ _ / ?` produces the matching
/// control code, and alt prefixes the sequence with ESC. Cursor, navigation
/// and function keys carry the xterm modifier parameter (`ESC [ 1 ; m A`)
/// when ctrl, alt or shift is held. With `app_cursor_mode` set (see
/// [`crate::Terminal::app_cursor_mode`]) unmodified arrows, home and end use
/// the `ESC O` form.
///
/// Returns `None` for unknown keys and whenever `cmd` is set: such presses
/// are application shortcuts, not terminal input.
pub fn encode_key(key: &str, modifiers: Modifiers, app_cursor_mode: bool) -> Option<Vec<u8>> {
    if modifiers.cmd {
        return None;
    }
    let mut chars = key.chars();
    let first = chars.next()?;
    if chars.next().is_none() {
        return Some(encode_char(first, modifiers));
    }

    // xterm modifier parameter: 1 + shift + 2 * alt + 4 * ctrl.
    let param =
        1 + u8::from(modifiers.shift) + 2 * u8::from(modifiers.alt) + 4 * u8::from(modifiers.ctrl);

    let name = key.to_ascii_lowercase();
    let seq = match name.as_str() {
        "space" => return Some(encode_char(' ', modifiers)),
        "enter" => return Some(alt_prefixed(modifiers, b"\r")),
        "escape" => return Some(alt_prefixed(modifiers, b"\x1b")),
        "tab" if modifiers.shift => return Some(alt_prefixed(modifiers, b"\x1b[Z")),
        "tab" => return Some(alt_prefixed(modifiers, b"\t")),
        "backspace" => {
            let byte: &[u8] = if modifiers.ctrl { b"\x08" } else { b"\x7f" };
            return Some(alt_prefixed(modifiers, byte));
        }
        "up" => cursor_key('A', param, app_cursor_mode),
        "down" => cursor_key('B', param, app_cursor_mode),
        "right" => cursor_key('C', param, app_cursor_mode),
        "left" => cursor_key('D', param, app_cursor_mode),
        "home" => cursor_key('H', param, app_cursor_mode),
        "end" => cursor_key('F', param, app_cursor_mode),
        "insert" => tilde_key(2, param),
        "delete" => tilde_key(3, param),
        "pageup" => tilde_key(5, param),
        "pagedown" => tilde_key(6, param),
        "f1" => ss3_key('P', param),
        "f2" => ss3_key('Q', param),
        "f3" => ss3_key('R', param),
        "f4" => ss3_key('S', param),
        "f5" => tilde_key(15, param),
        "f6" => tilde_key(17, param),
        "f7" => tilde_key(18, param),
        "f8" => tilde_key(19, param),
        "f9" => tilde_key(20, param),
        "f10" => tilde_key(21, param),
        "f11" => tilde_key(23, param),
        "f12" => tilde_key(24, param),
        _ => return None,
    };
    Some(seq.into_bytes())
}

fn alt_prefixed(modifiers: Modifiers, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 1);
    if modifiers.alt {
        out.push(0x1b);
    }
    out.extend_from_slice(bytes);
    out
}

fn encode_char(c: char, modifiers: Modifiers) -> Vec<u8> {
    let mut buf = [0u8; 4];
    let text = c.encode_utf8(&mut buf).as_bytes();
    match modifiers.ctrl.then(|| ctrl_code(c)).flatten() {
        Some(code) => alt_prefixed(modifiers, &[code]),
        None => alt_prefixed(modifiers, text),
    }
}

fn ctrl_code(c: char) -> Option<u8> {
    match c {
        'a'..='z' | 'A'..='Z' => Some(c.to_ascii_lowercase() as u8 - b'a' + 1),
        ' ' | '@' => Some(0x00),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' | '/' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

/// Arrows, home and end: `ESC [ X`, `ESC O X` in application mode, or
/// `ESC [ 1 ; m X` when modified.
fn cursor_key(final_char: char, param: u8, app_cursor_mode: bool) -> String {
    if param > 1 {
        format!("\x1b[1;{param}{final_char}")
    } else if app_cursor_mode {
        format!("\x1bO{final_char}")
    } else {
        format!("\x1b[{final_char}")
    }
}

/// F1 to F4: `ESC O X`, or `ESC [ 1 ; m X` when modified.
fn ss3_key(final_char: char, param: u8) -> String {
    if param > 1 {
        format!("\x1b[1;{param}{final_char}")
    } else {
        format!("\x1bO{final_char}")
    }
}

/// Keys encoded as `ESC [ n ~`, with `ESC [ n ; m ~` when modified.
fn tilde_key(code: u8, param: u8) -> String {
    if param > 1 {
        format!("\x1b[{code};{param}~")
    } else {
        format!("\x1b[{code}~")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers {
        ctrl: false,
        alt: false,
        shift: false,
        cmd: false,
    };

    fn enc(key: &str, modifiers: Modifiers) -> Option<Vec<u8>> {
        encode_key(key, modifiers, false)
    }

    fn ctrl() -> Modifiers {
        Modifiers { ctrl: true, ..NONE }
    }

    fn alt() -> Modifiers {
        Modifiers { alt: true, ..NONE }
    }

    fn shift() -> Modifiers {
        Modifiers {
            shift: true,
            ..NONE
        }
    }

    #[test]
    fn plain_keys() {
        assert_eq!(enc("enter", NONE), Some(b"\r".to_vec()));
        assert_eq!(enc("backspace", NONE), Some(vec![0x7f]));
        assert_eq!(enc("tab", NONE), Some(b"\t".to_vec()));
        assert_eq!(enc("escape", NONE), Some(vec![0x1b]));
        assert_eq!(enc("space", NONE), Some(b" ".to_vec()));
        assert_eq!(enc("a", NONE), Some(b"a".to_vec()));
        assert_eq!(enc("A", shift()), Some(b"A".to_vec()));
        assert_eq!(enc("é", NONE), Some("é".as_bytes().to_vec()));
        assert_eq!(enc("Enter", NONE), Some(b"\r".to_vec()));
    }

    #[test]
    fn navigation_keys() {
        assert_eq!(enc("up", NONE), Some(b"\x1b[A".to_vec()));
        assert_eq!(enc("down", NONE), Some(b"\x1b[B".to_vec()));
        assert_eq!(enc("right", NONE), Some(b"\x1b[C".to_vec()));
        assert_eq!(enc("left", NONE), Some(b"\x1b[D".to_vec()));
        assert_eq!(enc("home", NONE), Some(b"\x1b[H".to_vec()));
        assert_eq!(enc("end", NONE), Some(b"\x1b[F".to_vec()));
        assert_eq!(enc("pageup", NONE), Some(b"\x1b[5~".to_vec()));
        assert_eq!(enc("pagedown", NONE), Some(b"\x1b[6~".to_vec()));
        assert_eq!(enc("delete", NONE), Some(b"\x1b[3~".to_vec()));
        assert_eq!(enc("insert", NONE), Some(b"\x1b[2~".to_vec()));
    }

    #[test]
    fn application_cursor_mode() {
        assert_eq!(encode_key("up", NONE, true), Some(b"\x1bOA".to_vec()));
        assert_eq!(encode_key("left", NONE, true), Some(b"\x1bOD".to_vec()));
        assert_eq!(encode_key("home", NONE, true), Some(b"\x1bOH".to_vec()));
        // Modifiers win over application mode.
        assert_eq!(encode_key("up", ctrl(), true), Some(b"\x1b[1;5A".to_vec()));
        // Keys outside the cursor group are unaffected.
        assert_eq!(encode_key("pageup", NONE, true), Some(b"\x1b[5~".to_vec()));
    }

    #[test]
    fn function_keys() {
        assert_eq!(enc("f1", NONE), Some(b"\x1bOP".to_vec()));
        assert_eq!(enc("f4", NONE), Some(b"\x1bOS".to_vec()));
        assert_eq!(enc("f5", NONE), Some(b"\x1b[15~".to_vec()));
        assert_eq!(enc("f10", NONE), Some(b"\x1b[21~".to_vec()));
        assert_eq!(enc("f12", NONE), Some(b"\x1b[24~".to_vec()));
        assert_eq!(enc("f1", shift()), Some(b"\x1b[1;2P".to_vec()));
        assert_eq!(enc("f5", ctrl()), Some(b"\x1b[15;5~".to_vec()));
        assert_eq!(enc("f13", NONE), None);
    }

    #[test]
    fn ctrl_letters_and_punctuation() {
        assert_eq!(enc("a", ctrl()), Some(vec![0x01]));
        assert_eq!(enc("c", ctrl()), Some(vec![0x03]));
        assert_eq!(enc("D", ctrl()), Some(vec![0x04]));
        assert_eq!(enc("z", ctrl()), Some(vec![0x1a]));
        assert_eq!(enc("[", ctrl()), Some(vec![0x1b]));
        assert_eq!(enc("space", ctrl()), Some(vec![0x00]));
        assert_eq!(enc("?", ctrl()), Some(vec![0x7f]));
        assert_eq!(enc("backspace", ctrl()), Some(vec![0x08]));
        // No control code for digits: send the character.
        assert_eq!(enc("1", ctrl()), Some(b"1".to_vec()));
    }

    #[test]
    fn alt_prefixes_escape() {
        assert_eq!(enc("b", alt()), Some(b"\x1bb".to_vec()));
        assert_eq!(enc("enter", alt()), Some(b"\x1b\r".to_vec()));
        assert_eq!(enc("backspace", alt()), Some(b"\x1b\x7f".to_vec()));
        let ctrl_alt = Modifiers {
            ctrl: true,
            alt: true,
            ..NONE
        };
        assert_eq!(enc("a", ctrl_alt), Some(vec![0x1b, 0x01]));
        assert_eq!(enc("left", alt()), Some(b"\x1b[1;3D".to_vec()));
    }

    #[test]
    fn shift_tab_and_modified_arrows() {
        assert_eq!(enc("tab", shift()), Some(b"\x1b[Z".to_vec()));
        assert_eq!(enc("right", shift()), Some(b"\x1b[1;2C".to_vec()));
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            ..NONE
        };
        assert_eq!(enc("up", ctrl_shift), Some(b"\x1b[1;6A".to_vec()));
        assert_eq!(enc("delete", ctrl()), Some(b"\x1b[3;5~".to_vec()));
    }

    #[test]
    fn cmd_and_unknown_keys_are_not_encoded() {
        let cmd = Modifiers { cmd: true, ..NONE };
        assert_eq!(enc("c", cmd), None);
        assert_eq!(enc("enter", cmd), None);
        assert_eq!(enc("", NONE), None);
        assert_eq!(enc("nonsense", NONE), None);
    }
}
