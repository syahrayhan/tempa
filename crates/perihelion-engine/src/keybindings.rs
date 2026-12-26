//! `keybindings.json` in the data folder: an array of `key`, `command` and `when` rules, as
//! T3 Code keeps them. The file is the user's: it is read as far as it can be, written only
//! whole, and an entry Perihelion cannot read stays in it.

use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

pub const KEYBINDINGS_FILE: &str = "keybindings.json";
/// T3 Code's limits: the last rules count, and a condition is short and shallow.
pub const MAX_KEY_RULES: usize = 256;
const MAX_KEY: usize = 64;
const MAX_WHEN: usize = 256;
const MAX_DEPTH: usize = 64;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// A condition over named states. Nothing in it runs: it is only asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum When {
    Is(String),
    Not(Box<When>),
    And(Box<When>, Box<When>),
    Or(Box<When>, Box<When>),
}

/// One rule of the file, read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRule {
    pub command: String,
    /// The key as a shortcut: `mod-shift-k`.
    pub chord: String,
    pub when: Option<When>,
}

/// What the file holds that can be used, and what is wrong with the rest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeybindingsFile {
    pub rules: Vec<KeyRule>,
    pub problems: Vec<String>,
}

impl When {
    /// `None` for a condition that is too long, too deep or not a condition.
    pub fn parse(expression: &str) -> Option<When> {
        if expression.len() > MAX_WHEN {
            return None;
        }
        let mut tokens = Vec::new();
        let mut rest = expression.trim_start();
        while let Some(first) = rest.chars().next() {
            let len = if rest.starts_with("&&") || rest.starts_with("||") {
                2
            } else if matches!(first, '!' | '(' | ')') {
                1
            } else if first.is_ascii_alphabetic() || first == '_' {
                rest.find(|c: char| !(c.is_ascii_alphanumeric() || "_.-".contains(c)))
                    .unwrap_or(rest.len())
            } else {
                return None;
            };
            tokens.push(&rest[..len]);
            rest = rest[len..].trim_start();
        }
        let mut tokens = tokens.into_iter().peekable();
        let when = any_of(&mut tokens, 0)?;
        tokens.next().is_none().then_some(when)
    }

    /// The names it asks for, with whether each is asked to hold.
    pub fn names(&self) -> Vec<(&str, bool)> {
        fn walk<'a>(when: &'a When, holds: bool, found: &mut Vec<(&'a str, bool)>) {
            match when {
                When::Is(name) => found.push((name, holds)),
                When::Not(inner) => walk(inner, !holds, found),
                When::And(a, b) | When::Or(a, b) => {
                    walk(a, holds, found);
                    walk(b, holds, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(self, true, &mut found);
        found
    }
}

/// The name a new condition starts with, as T3 Code's builder picks it.
const NEW_NAME: &str = "terminalFocus";

/// What Settings' condition builder does to one part of a condition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WhenEdit {
    Name(String),
    /// Turns "not" on or off.
    Negate,
    /// Changes a group between "and" and "or".
    Operator,
    AddCondition,
    AddGroup,
    Remove,
}

impl When {
    pub fn new_condition() -> When {
        When::Is(NEW_NAME.to_owned())
    }

    /// The group T3 Code's builder adds: a name and its opposite.
    fn new_group(or: bool) -> When {
        let not = Box::new(When::Not(Box::new(Self::new_condition())));
        let first = Box::new(Self::new_condition());
        if or {
            When::Or(first, not)
        } else {
            When::And(first, not)
        }
    }

    /// The parts of a group: all of one "and" or "or" chain, or what a "not" holds.
    pub fn parts(&self) -> Vec<&When> {
        fn chain<'a>(when: &'a When, or: bool, found: &mut Vec<&'a When>) {
            match when {
                When::And(a, b) if !or => {
                    chain(a, or, found);
                    chain(b, or, found);
                }
                When::Or(a, b) if or => {
                    chain(a, or, found);
                    chain(b, or, found);
                }
                other => found.push(other),
            }
        }
        let mut found = Vec::new();
        match self {
            When::Is(_) => {}
            When::Not(inner) => found.push(&**inner),
            When::And(..) => chain(self, false, &mut found),
            When::Or(..) => chain(self, true, &mut found),
        }
        found
    }

    fn joined(mut parts: Vec<When>, or: bool) -> Option<When> {
        let mut all = (!parts.is_empty()).then(|| parts.remove(0))?;
        for part in parts {
            all = if or {
                When::Or(Box::new(all), Box::new(part))
            } else {
                When::And(Box::new(all), Box::new(part))
            };
        }
        Some(all)
    }

    /// The condition after `edit` to the part at `path`, a list of places in
    /// [`Self::parts`]. `None` when nothing is left of it.
    pub fn edit(&self, path: &[usize], edit: &WhenEdit) -> Option<When> {
        if let Some((&at, rest)) = path.split_first() {
            let mut parts: Vec<When> = self.parts().into_iter().cloned().collect();
            let Some(part) = parts.get(at) else {
                return Some(self.clone());
            };
            match part.edit(rest, edit) {
                Some(next) => parts[at] = next,
                None => drop(parts.remove(at)),
            }
            return match self {
                When::Not(_) => parts.pop().map(|inner| When::Not(Box::new(inner))),
                _ => Self::joined(parts, matches!(self, When::Or(..))),
            };
        }
        let or = matches!(self, When::Or(..));
        let added = |new: When| {
            let parts = match self {
                When::And(..) | When::Or(..) => self.parts().into_iter().cloned().collect(),
                _ => vec![self.clone()],
            };
            Self::joined([parts, vec![new]].concat(), or)
        };
        match edit {
            WhenEdit::Remove => None,
            WhenEdit::Name(name) => Some(match self {
                When::Not(inner) if matches!(**inner, When::Is(_)) => {
                    When::Not(Box::new(When::Is(name.clone())))
                }
                _ => When::Is(name.clone()),
            }),
            WhenEdit::Negate => Some(match self {
                When::Not(inner) => (**inner).clone(),
                other => When::Not(Box::new(other.clone())),
            }),
            WhenEdit::Operator => {
                let parts = self.parts().into_iter().cloned().collect();
                Self::joined(parts, !or)
            }
            WhenEdit::AddCondition => added(Self::new_condition()),
            WhenEdit::AddGroup => added(Self::new_group(!or)),
        }
    }
}

type Tokens<'a> = std::iter::Peekable<std::vec::IntoIter<&'a str>>;

fn any_of(tokens: &mut Tokens, depth: usize) -> Option<When> {
    let mut when = all_of(tokens, depth)?;
    while tokens.next_if_eq(&"||").is_some() {
        when = When::Or(Box::new(when), Box::new(all_of(tokens, depth)?));
    }
    Some(when)
}

fn all_of(tokens: &mut Tokens, depth: usize) -> Option<When> {
    let mut when = one(tokens, depth)?;
    while tokens.next_if_eq(&"&&").is_some() {
        when = When::And(Box::new(when), Box::new(one(tokens, depth)?));
    }
    Some(when)
}

fn one(tokens: &mut Tokens, depth: usize) -> Option<When> {
    if depth > MAX_DEPTH {
        return None;
    }
    match tokens.next()? {
        "!" => Some(When::Not(Box::new(one(tokens, depth + 1)?))),
        "(" => {
            let inner = any_of(tokens, depth + 1)?;
            tokens.next_if_eq(&")")?;
            Some(inner)
        }
        name if name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') => {
            Some(When::Is(name.to_owned()))
        }
        _ => None,
    }
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Brackets only where the reading would change without them.
        fn part(when: &When, f: &mut fmt::Formatter<'_>, wrap: fn(&When) -> bool) -> fmt::Result {
            if wrap(when) {
                write!(f, "({when})")
            } else {
                write!(f, "{when}")
            }
        }
        match self {
            When::Is(name) => f.write_str(name),
            When::Not(inner) => {
                f.write_str("!")?;
                part(inner, f, |w| matches!(w, When::And(..) | When::Or(..)))
            }
            When::And(a, b) => {
                part(a, f, |w| matches!(w, When::Or(..)))?;
                f.write_str(" && ")?;
                part(b, f, |w| matches!(w, When::And(..) | When::Or(..)))
            }
            When::Or(a, b) => {
                part(a, f, |_| false)?;
                f.write_str(" || ")?;
                part(b, f, |w| matches!(w, When::Or(..)))
            }
        }
    }
}

const NAMED_KEYS: &[(&str, &str)] = &[
    ("up", "arrowup"),
    ("down", "arrowdown"),
    ("left", "arrowleft"),
    ("right", "arrowright"),
    ("escape", "escape"),
    ("enter", "enter"),
    ("tab", "tab"),
    ("space", "space"),
    ("home", "home"),
    ("end", "end"),
    ("pageup", "pageup"),
    ("pagedown", "pagedown"),
    ("backspace", "backspace"),
    ("delete", "delete"),
    ("insert", "insert"),
];

/// `mod+shift+k` of the file as the shortcut `mod-shift-k`.
pub fn chord_from_key(key: &str) -> Option<String> {
    if key.len() > MAX_KEY {
        return None;
    }
    let key = key.trim().to_lowercase();
    let mut tokens: Vec<&str> = key.split('+').map(str::trim).collect();
    // `mod++` is the plus key: it splits into two empty tokens.
    if tokens.ends_with(&["", ""]) {
        tokens.truncate(tokens.len() - 2);
        tokens.push("+");
    }
    let [mut main, mut ctrl, mut alt, mut cmd, mut shift] = [false; 5];
    let mut pressed = None;
    for token in tokens {
        match token {
            "mod" => main = true,
            "ctrl" | "control" => ctrl = true,
            "alt" | "option" => alt = true,
            "cmd" | "meta" => cmd = true,
            "shift" => shift = true,
            other => {
                if pressed.is_some() {
                    return None;
                }
                let other = match other {
                    "esc" => "escape",
                    other => NAMED_KEYS
                        .iter()
                        .find(|(_, long)| *long == other)
                        .map_or(other, |(short, _)| short),
                };
                let named = NAMED_KEYS.iter().any(|(short, _)| *short == other);
                let function = other
                    .strip_prefix('f')
                    .is_some_and(|n| n.parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)));
                let single = other.chars().count() == 1
                    && other.chars().all(|c| !c.is_whitespace() && !c.is_control());
                if !(named || function || single) {
                    return None;
                }
                pressed = Some(other.to_owned());
            }
        }
    }
    let pressed = pressed?;
    let mut chord = String::new();
    for (held, name) in [
        (main, "mod-"),
        (ctrl, "ctrl-"),
        (alt, "alt-"),
        (cmd, "cmd-"),
        (shift, "shift-"),
    ] {
        if held {
            chord.push_str(name);
        }
    }
    Some(chord + &pressed)
}

/// The shortcut `mod-shift-k` as the file writes it.
pub fn key_from_chord(chord: &str) -> String {
    let mut written = String::new();
    let mut rest = chord;
    while let Some((name, after)) = ["mod", "ctrl", "alt", "cmd", "shift"]
        .iter()
        .find_map(|name| Some((*name, rest.strip_prefix(name)?.strip_prefix('-')?)))
    {
        written = written + name + "+";
        rest = after;
    }
    let long = NAMED_KEYS
        .iter()
        .find(|(short, _)| *short == rest)
        .map_or(rest, |(_, long)| long);
    written + long
}

/// An entry of the file as a rule, or why it is not one.
pub fn read_rule(entry: &Value) -> Result<KeyRule, String> {
    let text = |name: &str| entry.get(name).and_then(Value::as_str).map(str::trim);
    let (Some(key), Some(command)) = (text("key"), text("command")) else {
        return Err("it needs a \"key\" and a \"command\"".into());
    };
    if command.is_empty() || command.len() > MAX_KEY {
        return Err("its command is empty or too long".into());
    }
    let chord = chord_from_key(key).ok_or_else(|| format!("\"{key}\" is not a key"))?;
    let when = match entry.get("when") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .and_then(When::parse)
                .ok_or("its \"when\" condition can't be read")?,
        ),
    };
    Ok(KeyRule {
        command: command.to_owned(),
        chord,
        when,
    })
}

/// The rule as an entry of the file.
pub fn rule_entry(rule: &KeyRule) -> Value {
    let mut entry = Map::new();
    entry.insert("key".into(), key_from_chord(&rule.chord).into());
    entry.insert("command".into(), rule.command.clone().into());
    if let Some(when) = &rule.when {
        entry.insert("when".into(), when.to_string().into());
    }
    Value::Object(entry)
}

/// The entries of the file's text; an empty file has none.
fn entries(text: &str) -> Result<Vec<Value>, String> {
    // Some Windows editors put a byte order mark first.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(text).map_err(|error| format!("it is not a list of rules ({error})"))
}

/// The text of the file, or `None` when there is none.
pub fn keybindings_text(path: &Path) -> Result<Option<String>, String> {
    match std::fs::metadata(path) {
        Ok(found) if found.len() > MAX_FILE_BYTES => return Err("it is over 1 MiB".into()),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    }
    std::fs::read_to_string(path)
        .map(Some)
        .map_err(|error| error.to_string())
}

/// Reads rules out of the file's text. A list that cannot be read gives no rules.
pub fn parse_keybindings(text: Result<Option<String>, String>) -> KeybindingsFile {
    let mut file = KeybindingsFile::default();
    let found = match text.and_then(|text| entries(&text.unwrap_or_default())) {
        Ok(found) => found,
        Err(error) => {
            file.problems.push(format!(
                "{KEYBINDINGS_FILE} can't be read, so the default shortcuts apply: {error}."
            ));
            return file;
        }
    };
    for (ix, entry) in found.iter().enumerate() {
        match read_rule(entry) {
            Ok(rule) => file.rules.push(rule),
            Err(error) => file.problems.push(format!(
                "Rule {} of {KEYBINDINGS_FILE} is left out: {error}.",
                ix + 1
            )),
        }
    }
    let over = file.rules.len().saturating_sub(MAX_KEY_RULES);
    file.rules.drain(..over);
    if over > 0 {
        file.problems.push(format!(
            "{KEYBINDINGS_FILE} has over {MAX_KEY_RULES} rules, so the first {over} are left out."
        ));
    }
    file
}

/// Reads the file as it is now, applies `change` to its entries and writes it whole. A file
/// that cannot be read is left alone.
pub fn change_keybindings(
    path: &Path,
    change: impl FnOnce(&mut Vec<Value>) -> Result<(), String>,
) -> Result<(), String> {
    let mut found = entries(&keybindings_text(path)?.unwrap_or_default())
        .map_err(|error| format!("Fix {KEYBINDINGS_FILE} first: {error}."))?;
    // The rename below would get round the file's own permissions.
    if std::fs::metadata(path).is_ok_and(|found| found.permissions().readonly()) {
        return Err(format!(
            "{KEYBINDINGS_FILE} is read-only. Allow writing to it to change shortcuts here."
        ));
    }
    change(&mut found)?;
    let mut text = serde_json::to_string_pretty(&found).map_err(|error| error.to_string())?;
    text.push('\n');
    replace(path, text.as_bytes())
        .map_err(|error| format!("Couldn't write {KEYBINDINGS_FILE}: {error}"))
}

/// Writes through a file beside the target and renames it over, following a link to where
/// the user keeps the file.
fn replace(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let target: PathBuf = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut temporary = target.clone().into_os_string();
    temporary.push(format!(".{}.new", std::process::id()));
    let written = std::fs::File::create(&temporary).and_then(|mut file| {
        if let Ok(known) = std::fs::metadata(&target) {
            file.set_permissions(known.permissions())?;
        }
        file.write_all(content)?;
        file.sync_all()?;
        std::fs::rename(&temporary, &target)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_conditions_read_and_write_back() {
        for (written, chord) in [
            ("mod+shift+k", "mod-shift-k"),
            ("Shift+Mod+K", "mod-shift-k"),
            ("mod++", "mod-+"),
            ("alt+arrowup", "alt-up"),
            ("esc", "escape"),
            ("ctrl+option+[", "ctrl-alt-["),
            ("meta+f6", "cmd-f6"),
            ("c", "c"),
        ] {
            assert_eq!(chord_from_key(written).as_deref(), Some(chord), "{written}");
            assert_eq!(
                chord_from_key(&key_from_chord(chord)).as_deref(),
                Some(chord)
            );
        }
        for bad in ["", "mod+", "mod+a+b", "shift", "mod+banana", "a b", "f99"] {
            assert_eq!(chord_from_key(bad), None, "{bad}");
        }
        for text in [
            "terminalFocus",
            "!terminalFocus && !previewFocus",
            "!terminalFocus && (!editableFocus || (composerFocus && composerEmpty))",
            "a || b && c",
            "!(a || b)",
        ] {
            let when = When::parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(When::parse(&when.to_string()), Some(when), "{text}");
        }
        for bad in ["", "a &&", "a b", "(a", "a)", "1", "a && $(rm)", "a == b"] {
            assert_eq!(When::parse(bad), None, "{bad}");
        }
        // Depth and length are limited.
        assert_eq!(When::parse(&format!("{}a", "!".repeat(100))), None);
        let deep = format!("{}a{}", "(".repeat(100), ")".repeat(100));
        assert_eq!(When::parse(&deep), None);
        assert_eq!(When::parse(&"a && ".repeat(100)), None);
    }

    #[test]
    fn a_bad_rule_is_named_and_kept_and_a_bad_file_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEYBINDINGS_FILE);
        std::fs::write(
            &path,
            r#"[{"key":"mod+g","command":"a.b"},{"key":"mod+","command":"c","note":1},
               {"key":"mod+h","command":"d","when":"a &&"},42]"#,
        )
        .unwrap();
        let read = parse_keybindings(keybindings_text(&path));
        assert_eq!(read.rules.len(), 1);
        assert_eq!(read.problems.len(), 3);
        assert!(read.problems[0].starts_with("Rule 2 "), "{read:?}");
        change_keybindings(&path, |entries| {
            entries.push(rule_entry(&read.rules[0]));
            Ok(())
        })
        .unwrap();
        let kept: Vec<Value> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(kept.len(), 5);
        assert_eq!(kept[1]["note"], 1);
        assert_eq!(kept[3], 42);

        std::fs::write(&path, "[{oops").unwrap();
        let read = parse_keybindings(keybindings_text(&path));
        assert!(read.rules.is_empty());
        assert!(read.problems[0].contains("default shortcuts"), "{read:?}");
        assert!(change_keybindings(&path, |_| Ok(())).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[{oops");
        // No file is no rules and no problem.
        let none = parse_keybindings(keybindings_text(&dir.path().join("none.json")));
        assert_eq!(none, KeybindingsFile::default());
    }

    #[test]
    fn rules_over_the_limit_are_named() {
        let rule = r#"{"key":"mod+g","command":"a.b"}"#;
        let list = |count| format!("[{}]", vec![rule; count].join(","));
        let read = parse_keybindings(Ok(Some(list(MAX_KEY_RULES))));
        assert_eq!((read.rules.len(), read.problems.len()), (MAX_KEY_RULES, 0));
        let read = parse_keybindings(Ok(Some(list(MAX_KEY_RULES + 2))));
        assert_eq!(read.rules.len(), MAX_KEY_RULES);
        assert_eq!(
            read.problems,
            ["keybindings.json has over 256 rules, so the first 2 are left out."]
        );
    }

    #[test]
    fn a_read_only_file_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEYBINDINGS_FILE);
        std::fs::write(&path, "[]").unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions).unwrap();
        let error = change_keybindings(&path, |entries| {
            entries.push(42.into());
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("read-only"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[]");
    }

    #[test]
    fn a_byte_order_mark_is_skipped() {
        let text = "\u{feff}[{\"key\":\"mod+g\",\"command\":\"a.b\"}]";
        let read = parse_keybindings(Ok(Some(text.into())));
        assert_eq!((read.rules.len(), read.problems.len()), (1, 0), "{read:?}");
        let empty = parse_keybindings(Ok(Some("\u{feff}".into())));
        assert_eq!(empty, KeybindingsFile::default());
    }

    #[test]
    fn the_builder_edits_groups_as_t3_does() {
        let when = |text: &str| When::parse(text).unwrap();
        let edit = |text: &str, path: &[usize], how: WhenEdit| {
            when(text).edit(path, &how).map(|when| when.to_string())
        };
        let kept = |text: &str| Some(text.to_owned());
        // A chain is one group, however it was bracketed.
        assert_eq!(when("a && (b && c)").parts().len(), 3);
        assert_eq!(edit("a && !b", &[1], WhenEdit::Negate), kept("a && b"));
        assert_eq!(
            edit("a && !b", &[1], WhenEdit::Name("c".into())),
            kept("a && !c")
        );
        assert_eq!(edit("a && b", &[], WhenEdit::Operator), kept("a || b"));
        assert_eq!(edit("a && b && c", &[1], WhenEdit::Remove), kept("a && c"));
        assert_eq!(edit("a && b", &[0], WhenEdit::Remove), kept("b"));
        assert_eq!(edit("a", &[], WhenEdit::Remove), None);
        assert_eq!(
            edit("a || b", &[], WhenEdit::AddCondition),
            kept("a || b || terminalFocus")
        );
        assert_eq!(
            edit("a", &[], WhenEdit::AddCondition),
            kept("a && terminalFocus")
        );
        assert_eq!(
            edit("a && b", &[], WhenEdit::AddGroup),
            kept("a && b && (terminalFocus || !terminalFocus)")
        );
        assert_eq!(
            edit("!(a || b)", &[0, 1], WhenEdit::Name("c".into())),
            kept("!(a || c)")
        );
        assert_eq!(edit("!(a || b)", &[], WhenEdit::Negate), kept("a || b"));
    }
}
