//! The SnapShot shortcut: a pair of one modifier's two keys, or a chord. The
//! pair is seen from the modifiers held and a count of keys pressed, never
//! from which keys those are (T3 Code's `modifierPair.jxa.js`, MIT).

use super::{Modifier, SnapShortcut};

/// How long after one capture the shortcut is ignored.
pub const COOLDOWN: std::time::Duration = std::time::Duration::from_millis(200);

impl Modifier {
    pub const ALL: [Modifier; 4] = [Self::Shift, Self::Meta, Self::Control, Self::Alt];

    /// The bits of the modifier flags for its left and right key on macOS.
    pub fn masks(self) -> (u64, u64) {
        match self {
            Self::Shift => (0x2, 0x4),
            Self::Control => (0x1, 0x2000),
            Self::Alt => (0x20, 0x40),
            Self::Meta => (0x8, 0x10),
        }
    }

    pub fn label(self) -> &'static str {
        match (self, cfg!(target_os = "macos")) {
            (Self::Shift, _) => "Shift",
            (Self::Meta, true) => "Command",
            (Self::Meta, false) => "Super",
            (Self::Control, true) => "Control",
            (Self::Control, false) => "Ctrl",
            (Self::Alt, true) => "Option",
            (Self::Alt, false) => "Alt",
        }
    }

    pub fn pair_label(self) -> String {
        format!("{0} + {0}", self.label())
    }
}

/// Both keys of a modifier held together, as macOS reports them.
pub struct PairWatch {
    left: u64,
    right: u64,
    down: bool,
    idle_keys: u32,
}

impl PairWatch {
    pub fn new(modifier: Modifier, keys_pressed: u32) -> Self {
        let (left, right) = modifier.masks();
        Self {
            left,
            right,
            // A pair already held counts only once it was let go.
            down: true,
            idle_keys: keys_pressed,
        }
    }

    /// Whether the pair has just been pressed. A key pressed since the two
    /// were last both up means typing, such as Shifts rolled for capitals.
    pub fn look(&mut self, flags: u64, keys_pressed: u32) -> bool {
        let both = self.left | self.right;
        let down = flags & both == both;
        let fired = down && !self.down && keys_pressed == self.idle_keys;
        self.down = down;
        if flags & both == 0 {
            self.idle_keys = keys_pressed;
        }
        fired
    }
}

/// A chord as macOS takes it: a virtual key code and Carbon modifier bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub key: u32,
    pub modifiers: u32,
}

/// `chord` in parts: its modifiers as (cmd, shift, alt, ctrl) and its key.
fn parts(chord: &str) -> ([bool; 4], &str) {
    let mut held = [false; 4];
    let mut rest = chord;
    while let Some((modifier, after)) = rest.split_once('-') {
        let at = match modifier {
            "cmd" => 0,
            "shift" => 1,
            "alt" => 2,
            "ctrl" => 3,
            _ => break,
        };
        held[at] = true;
        rest = after;
    }
    (held, rest)
}

/// US key codes. shortcut: another keyboard layout keeps the key's place, not
/// its letter; translate by the current layout if that is asked for.
fn key_code(key: &str) -> Option<u32> {
    const CODES: &[(&str, u32)] = &[
        ("a", 0),
        ("s", 1),
        ("d", 2),
        ("f", 3),
        ("h", 4),
        ("g", 5),
        ("z", 6),
        ("x", 7),
        ("c", 8),
        ("v", 9),
        ("b", 11),
        ("q", 12),
        ("w", 13),
        ("e", 14),
        ("r", 15),
        ("y", 16),
        ("t", 17),
        ("1", 18),
        ("2", 19),
        ("3", 20),
        ("4", 21),
        ("6", 22),
        ("5", 23),
        ("=", 24),
        ("9", 25),
        ("7", 26),
        ("-", 27),
        ("8", 28),
        ("0", 29),
        ("]", 30),
        ("o", 31),
        ("u", 32),
        ("[", 33),
        ("i", 34),
        ("p", 35),
        ("enter", 36),
        ("l", 37),
        ("j", 38),
        ("'", 39),
        ("k", 40),
        (";", 41),
        ("\\", 42),
        (",", 43),
        ("/", 44),
        ("n", 45),
        ("m", 46),
        (".", 47),
        ("tab", 48),
        ("space", 49),
        ("`", 50),
        ("backspace", 51),
        ("escape", 53),
        ("f5", 96),
        ("f6", 97),
        ("f7", 98),
        ("f3", 99),
        ("f8", 100),
        ("f9", 101),
        ("f11", 103),
        ("f10", 109),
        ("f12", 111),
        ("home", 115),
        ("pageup", 116),
        ("delete", 117),
        ("f4", 118),
        ("end", 119),
        ("f2", 120),
        ("pagedown", 121),
        ("f1", 122),
        ("left", 123),
        ("right", 124),
        ("down", 125),
        ("up", 126),
    ];
    CODES
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, code)| *code)
}

/// None when the chord has no modifier or its key can't be registered.
pub fn chord(text: &str) -> Option<Chord> {
    let ([cmd, shift, alt, ctrl], key) = parts(text);
    let modifiers = [(cmd, 0x100), (shift, 0x200), (alt, 0x800), (ctrl, 0x1000)]
        .into_iter()
        .filter(|(held, _)| *held)
        .map(|(_, bit)| bit)
        .sum::<u32>();
    (modifiers != 0).then_some(Chord {
        key: key_code(key)?,
        modifiers,
    })
}

/// Why `text` would take a key other apps need.
pub fn system_conflict(text: &str) -> Option<String> {
    let (held, key) = parts(text);
    if held.iter().filter(|held| **held).count() != 1 {
        return None;
    }
    let [cmd, shift, alt, ctrl] = held;
    if shift {
        return Some(
            "Shift combinations are used for typing and text selection. Add another modifier."
                .into(),
        );
    }
    let main = if cfg!(target_os = "macos") { cmd } else { ctrl };
    if main {
        let action = match key {
            "a" => "Select All",
            "c" => "Copy",
            "f" => "Find",
            "n" => "New",
            "o" => "Open",
            "p" => "Print",
            "q" => "Quit",
            "s" => "Save",
            "t" => "New Tab",
            "v" => "Paste",
            "w" => "Close Window",
            "x" => "Cut",
            "z" => "Undo",
            _ => "",
        };
        return (!action.is_empty()).then(|| format!("This shortcut is {action} in most apps."));
    }
    if ctrl && ["c", "d", "z"].contains(&key) {
        return Some("This shortcut controls running commands in terminals.".into());
    }
    if alt && key == "tab" {
        return Some("The system uses Alt+Tab to switch apps.".into());
    }
    if cmd && ["l", "space"].contains(&key) {
        return Some("The system already uses this shortcut.".into());
    }
    None
}

impl SnapShortcut {
    /// A pair's name; a chord is drawn as keys by the UI.
    pub fn taken_message(&self) -> String {
        match self {
            Self::Pair(modifier) => {
                format!("{} is not available on this system.", modifier.pair_label())
            }
            Self::Chord(_) => "This shortcut is already used by the system or another app.".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_fires_once_and_never_while_typing() {
        let (left, right) = Modifier::Shift.masks();
        let mut watch = PairWatch::new(Modifier::Shift, 5);
        assert!(!watch.look(left, 5));
        assert!(watch.look(left | right, 5));
        assert!(!watch.look(left | right, 5), "held, not pressed again");
        assert!(!watch.look(0, 5));
        // A capital typed between: rolled Shifts do not fire.
        assert!(!watch.look(left, 6));
        assert!(!watch.look(left | right, 6));
        assert!(!watch.look(0, 6));
        assert!(watch.look(left | right, 6));
        // One held since before the watch is not a press of it.
        let mut held = PairWatch::new(Modifier::Shift, 0);
        assert!(!held.look(left | right, 0));
        assert!(!held.look(0, 0));
        assert!(held.look(left | right, 0));
        // Another modifier's pair is not this one.
        let (alt_left, alt_right) = Modifier::Alt.masks();
        assert!(!PairWatch::new(Modifier::Shift, 0).look(alt_left | alt_right, 0));
    }

    #[test]
    fn chords_are_read_and_the_common_ones_refused() {
        assert_eq!(
            chord("ctrl-shift-2"),
            Some(Chord {
                key: 19,
                modifiers: 0x1200
            })
        );
        assert_eq!(chord("cmd--").map(|c| c.key), Some(27));
        assert_eq!(chord("2"), None);
        assert_eq!(chord("cmd-unknown"), None);
        assert!(system_conflict("shift-a").unwrap().starts_with("Shift"));
        let save = if cfg!(target_os = "macos") {
            "cmd-s"
        } else {
            "ctrl-s"
        };
        assert_eq!(
            system_conflict(save).as_deref(),
            Some("This shortcut is Save in most apps.")
        );
        assert_eq!(system_conflict("ctrl-shift-2"), None);
    }
}
