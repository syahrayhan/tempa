//! `request_secret`: an agent asks, the user types into a private card in the app,
//! and the agent gets a file path, never the value.
//!
//! Who can read a value, when and for how long:
//! - typed: only this app's memory, in the card's fields, until saved or declined.
//! - saved: a 0600 file in a 0700 folder of the data folder, so every process of
//!   this user, the agent's commands and other agents' included, for 24 hours.
//! - never: the database, a log, the chat, the bridge socket, a command line or
//!   an environment variable. The agent and history see only the path.
//! - removed by an hourly sweep and at start; while the app is closed it stays.
//! - an agent can still print the file, which puts the value in its transcript;
//!   backups can copy the folder. Malware running as this user is not defended.
//!
//! Only the token of the chat's own session can open a card. What the agent says
//! is shown as one line of plain text, apart from the app's own words, and its
//! link is `https`, or this computer, with no sign-in that could pass for a host.

use std::io::Write as _;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value, json};

use crate::engine::Engine;
use crate::error::{Error, Result};

/// The tool's name in Perihelion's MCP server.
pub const REQUEST_SECRET_TOOL: &str = "request_secret";
/// How long a saved value's file is kept.
const FILE_LIFE: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a card waits unless the agent says otherwise, and at most.
const DEFAULT_WAIT_MS: u64 = 10 * 60 * 1000;
pub(crate) const MAX_WAIT: Duration = Duration::from_secs(60 * 60);
const MAX_FIELDS: usize = 8;
/// Characters of one line of a card, of its reason and of its link.
const LABEL_CHARS: usize = 200;
const REASON_CHARS: usize = 2_000;
const URL_CHARS: usize = 2_000;
/// How much of a host the card shows.
const HOST_CHARS: usize = 48;

/// One input of a card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretField {
    /// The key of the answer's file; `None` for the one value of a card without fields.
    pub name: Option<String>,
    pub label: String,
    pub placeholder: String,
    /// Masked while typed.
    pub secret: bool,
    pub optional: bool,
}

/// What one card asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretAsk {
    pub label: String,
    pub reason: String,
    /// A page to get the value from.
    pub url: Option<String>,
    pub fields: Vec<SecretField>,
    pub wait: Duration,
}

impl SecretAsk {
    /// Where the link goes, with its port, for the card to show. A long one by
    /// its end: whose site it is stands there.
    pub fn url_host(&self) -> Option<String> {
        let url = url::Url::parse(self.url.as_deref()?).ok()?;
        // A parsed host is ASCII: any byte index is a character's.
        let mut host = url.host_str()?.to_owned();
        if host.len() > HOST_CHARS {
            host.replace_range(..host.len() - HOST_CHARS, "\u{2026}");
        }
        Some(match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host,
        })
    }

    /// Reads the tool's arguments. What can't be shown or honoured is refused.
    pub fn parse(args: &Value) -> std::result::Result<Self, String> {
        let text = |value: &Value, key: &str| {
            value[key]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        // What the card shows: nothing hidden, one line, and no longer than it holds.
        let shown = |value: &Value, key: &str, chars: usize| {
            value[key]
                .as_str()
                .map(|text| crate::untrusted::label(text, chars))
                .filter(|text| !text.is_empty())
        };
        let label = shown(args, "label", LABEL_CHARS).ok_or("label is required")?;
        let reason = shown(args, "reason", REASON_CHARS).ok_or("reason is required")?;
        if args.get("value").is_some() {
            return Err(
                "Perihelion does not take a secret as an argument. Ask with a card.".into(),
            );
        }
        if args["delivery"].as_str().is_some_and(|how| how != "file") {
            return Err("Perihelion delivers secrets as files only: use delivery \"file\".".into());
        }
        let url = match text(args, "url") {
            Some(url) => Some(web_address(&url).ok_or(
                "url must be an https address, or http for this computer, with no sign-in in it",
            )?),
            None => None,
        };
        let fields = match args.get("fields").filter(|fields| !fields.is_null()) {
            None => vec![SecretField {
                name: None,
                label: label.clone(),
                placeholder: shown(args, "placeholder", LABEL_CHARS)
                    .unwrap_or_else(|| "Paste the secret".to_owned()),
                secret: true,
                optional: false,
            }],
            Some(fields) => {
                let fields = fields
                    .as_array()
                    .filter(|fields| (1..=MAX_FIELDS).contains(&fields.len()))
                    .ok_or("fields must be a list of 1 to 8 entries")?;
                let mut out: Vec<SecretField> = Vec::new();
                for field in fields {
                    let name = text(field, "name")
                        .filter(|name| field_name(name))
                        .ok_or("each field name must start with a letter and use up to 32 letters, digits or _")?;
                    if out.iter().any(|f| f.name.as_deref() == Some(&name)) {
                        return Err("Field names must be unique.".into());
                    }
                    out.push(SecretField {
                        label: shown(field, "label", LABEL_CHARS)
                            .ok_or("each field needs a label")?,
                        name: Some(name),
                        placeholder: shown(field, "placeholder", LABEL_CHARS).unwrap_or_default(),
                        secret: field["secret"].as_bool() != Some(false),
                        optional: field["optional"].as_bool() == Some(true),
                    });
                }
                out
            }
        };
        Ok(Self {
            label,
            reason,
            url,
            fields,
            wait: Duration::from_millis(
                args["timeoutMs"]
                    .as_u64()
                    .unwrap_or(DEFAULT_WAIT_MS)
                    .clamp(1_000, MAX_WAIT.as_millis() as u64),
            ),
        })
    }
}

/// The link a card may offer: `https`, or `http` to this computer. A sign-in
/// before the host could be read as the host.
fn web_address(text: &str) -> Option<String> {
    if text.len() > URL_CHARS {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    let secure =
        url.scheme() == "https" || url.scheme() == "http" && crate::limit_sources::loopback(&url);
    let plain = url.username().is_empty() && url.password().is_none();
    (secure && plain && url.has_host()).then(|| url.to_string())
}

fn field_name(name: &str) -> bool {
    name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// How a card ended without a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsaved {
    Declined,
    Cancelled,
    TimedOut,
}

impl Unsaved {
    /// The tool's answer.
    pub fn answer(self) -> Value {
        let (status, note) = match self {
            Self::Declined => (
                "declined",
                "The user declined. Don't ask for it in chat or another way; say what's blocked and go on without it.",
            ),
            Self::Cancelled => (
                "cancelled",
                "The card closed with the run. Ask again only if the secret is still needed.",
            ),
            Self::TimedOut => (
                "timed_out",
                "No answer in time. Don't ask in chat; ask again only if it is still needed.",
            ),
        };
        json!({"status": status, "note": note})
    }
}

impl crate::BridgeCall {
    /// Answers a card. The files a saved answer names are removed when it can't
    /// reach the agent.
    pub fn answer_secret(self, answer: Value) {
        let files = answer["files"]
            .as_object()
            .into_iter()
            .flat_map(Map::values)
            .chain([&answer["file"]])
            .filter_map(Value::as_str)
            .map(PathBuf::from)
            .collect();
        let text = json!({"type": "text", "text": answer.to_string()});
        self.answer_with_files(Ok(vec![text]), files);
    }
}

/// The tool's definition.
pub(crate) fn tool() -> Value {
    json!({
        "name": REQUEST_SECRET_TOOL,
        "description": "Ask for secrets in a private card, one value per single-line input; never combine values in one. Open it, don't offer it. Returns a file read only in its command, e.g. `adb pair <ip:port> \"$(cat <file>)\"`, never print it. Asked how: call now. Sign-in link: `url`. Never from an old thread.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "label": {"type": "string", "description": "Card title, such as 'GitHub webhook secret'."},
                "reason": {"type": "string", "description": "What it is for and where to get it. A link goes in `url`."},
                "url": {"type": "string", "description": "Sign-in or setup page for the value (https; http for this computer only). Shown as a button."},
                "placeholder": {"type": "string"},
                "delivery": {"type": "string", "enum": ["file"]},
                "fields": {
                    "type": "array",
                    "maxItems": MAX_FIELDS,
                    "description": "Values only the user has, in one card, e.g. email + password. Returns `files` by name.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string"},
                            "label": {"type": "string"},
                            "placeholder": {"type": "string"},
                            "secret": {"type": "boolean", "description": "false shows the typed value, e.g. an email."},
                            "optional": {"type": "boolean", "description": "true: may be left empty, then missing from `files`."}
                        },
                        "required": ["name", "label"]
                    }
                },
                "timeoutMs": {"type": "integer", "minimum": 1000, "maximum": MAX_WAIT.as_millis() as u64, "description": "Default 10 minutes."}
            },
            "required": ["label", "reason"]
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false},
        "_meta": {"anthropic/alwaysLoad": true}
    })
}

impl Engine {
    pub(crate) fn secret_files_dir(&self) -> PathBuf {
        self.data_dir().join("secret-files")
    }

    /// Writes `value` to a new file only this user can read and returns its path.
    /// Never log `value`; errors name none of it.
    pub fn write_secret_file(&self, value: &str) -> Result<PathBuf> {
        let dir = self.secret_files_dir();
        let failed = |e| Error::io("saving the secret".to_owned(), e);
        private_dir(&dir).map_err(failed)?;
        let file = dir.join(uuid::Uuid::new_v4().simple().to_string());
        let mut options = std::fs::OpenOptions::new();
        // `create_new` follows and replaces nothing.
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let written = options
            .open(&file)
            .and_then(|mut out| out.write_all(value.as_bytes()));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&file);
            return Err(failed(e));
        }
        Ok(file)
    }

    /// The tool's answer for a saved card: one file per filled field. Values
    /// pair with `ask.fields`; an empty one is left out. Nothing stays when a
    /// file can't be written.
    pub fn save_secret_answer(&self, ask: &SecretAsk, values: &[String]) -> Result<Value> {
        let mut written: Vec<PathBuf> = Vec::new();
        let mut files = Map::new();
        let mut single = None;
        for (field, value) in ask.fields.iter().zip(values) {
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            match self.write_secret_file(value) {
                Ok(file) => {
                    let path = Value::from(file.to_string_lossy().into_owned());
                    match &field.name {
                        Some(name) => {
                            files.insert(name.clone(), path);
                        }
                        None => single = Some(path),
                    }
                    written.push(file);
                }
                Err(error) => {
                    for file in written {
                        let _ = std::fs::remove_file(file);
                    }
                    return Err(error);
                }
            }
        }
        Ok(match single {
            Some(file) => json!({"status": "saved", "file": file}),
            None => json!({"status": "saved", "files": files}),
        })
    }

    /// Removes the files older than [`FILE_LIFE`].
    pub fn sweep_secret_files(&self) {
        sweep(&self.secret_files_dir(), SystemTime::now());
    }
}

/// Makes `dir` as a folder only this user can open. A link in its place is refused.
fn private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    if !std::fs::symlink_metadata(dir)?.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    #[cfg(unix)]
    std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    Ok(())
}

fn sweep(dir: &std::path::Path, now: SystemTime) {
    // A link in its place leads to files that are not ours.
    if !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            // A clock set back keeps nothing longer.
            .is_ok_and(|then| now.duration_since(then).unwrap_or(FILE_LIFE) >= FILE_LIFE);
        if old && let Err(error) = std::fs::remove_file(entry.path()) {
            log::warn!("removing an expired secret file failed: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "sk-test-0123456789";

    fn ask(args: Value) -> std::result::Result<SecretAsk, String> {
        SecretAsk::parse(&args)
    }

    #[test]
    fn a_card_is_read_from_the_arguments_and_bad_ones_are_refused() {
        let one = ask(json!({"label": "Key", "reason": "why"})).unwrap();
        assert_eq!(one.fields.len(), 1);
        assert!(one.fields[0].secret);
        assert_eq!(one.wait, Duration::from_secs(600));
        let two = ask(
            json!({"label": "Login", "reason": "why", "timeoutMs": 1, "fields": [
            {"name": "email", "label": "Email", "secret": false},
            {"name": "password", "label": "Password", "optional": true}]}),
        )
        .unwrap();
        assert!(!two.fields[0].secret && two.fields[1].optional);
        assert_eq!(two.wait, Duration::from_secs(1));
        for bad in [
            json!({"reason": "why"}),
            json!({"label": "Key"}),
            json!({"label": "Key", "reason": "why", "value": SECRET}),
            json!({"label": "Key", "reason": "why", "delivery": "secretRef"}),
            json!({"label": "Key", "reason": "why", "url": "file:///etc/passwd"}),
            json!({"label": "Key", "reason": "why", "fields": []}),
            json!({"label": "Key", "reason": "why", "fields": [{"name": "../x", "label": "X"}]}),
            json!({"label": "Key", "reason": "why", "fields": [
                {"name": "a", "label": "A"}, {"name": "a", "label": "B"}]}),
        ] {
            let error = ask(bad.clone()).unwrap_err();
            assert!(!error.contains(SECRET), "{bad}: {error}");
        }
    }

    #[test]
    fn what_a_card_shows_is_plain_short_and_leads_where_it_says() {
        let long = "x".repeat(1_000_000);
        let hidden = "Deploy\u{202e}key\nApproved by\u{200b} Perihelion";
        let card = ask(json!({
            "label": hidden, "reason": long, "placeholder": long,
            "url": "http://localhost:3000/tokens",
        }))
        .unwrap();
        assert_eq!(card.label, "Deploykey Approved by Perihelion");
        assert_eq!(card.reason.chars().count(), REASON_CHARS);
        assert_eq!(card.fields[0].placeholder.chars().count(), LABEL_CHARS);
        assert_eq!(card.url_host().as_deref(), Some("localhost:3000"));
        let deep = format!(
            "https://github.com.{}.evil.example:444/",
            "login.".repeat(30) + "x"
        );
        let host = ask(json!({"label": "L", "reason": "r", "url": deep}))
            .unwrap()
            .url_host()
            .unwrap();
        assert!(host.starts_with('\u{2026}') && host.ends_with(".x.evil.example:444"));
        assert_eq!(host.chars().count(), 1 + HOST_CHARS + ":444".len());
        let fields = ask(json!({"label": "L", "reason": "r", "fields": [
            {"name": "a", "label": hidden, "placeholder": long}]}))
        .unwrap()
        .fields;
        assert_eq!(fields[0].label, card.label);
        assert_eq!(fields[0].placeholder.chars().count(), LABEL_CHARS);
        for bad in [
            "http://example.com/tokens",
            "https://github.com@evil.example/tokens",
            "https://user:pass@example.com/",
            &format!("https://example.com/{long}"),
        ] {
            let args = json!({"label": "L", "reason": "r", "url": bad});
            assert!(ask(args).is_err(), "{:.60}", bad);
        }
        assert!(ask(json!({"label": "\u{200b}", "reason": "r"})).is_err());
    }

    #[test]
    fn a_saved_value_goes_to_a_private_file_that_expires_and_never_to_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db.sqlite");
        let engine = Engine::on_file(&dir.path().join("data"), &db).unwrap();
        let ask = ask(json!({"label": "L", "reason": "r", "fields": [
            {"name": "token", "label": "Token"},
            {"name": "note", "label": "Note", "optional": true}]}))
        .unwrap();
        let answer = engine
            .save_secret_answer(&ask, &[format!(" {SECRET}\n"), String::new()])
            .unwrap();
        assert!(!answer.to_string().contains(SECRET));
        assert!(answer["files"].get("note").is_none());
        let file = PathBuf::from(answer["files"]["token"].as_str().unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), SECRET);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |path: &std::path::Path| {
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777
            };
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(file.parent().unwrap()), 0o700);
        }
        for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
            if entry.path().is_file() {
                let bytes = std::fs::read(entry.path()).unwrap();
                assert!(!bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
            }
        }

        let folder = file.parent().unwrap();
        sweep(folder, SystemTime::now());
        assert!(file.exists(), "still young");
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(folder, &link).unwrap();
            sweep(&link, SystemTime::now() + FILE_LIFE);
            assert!(file.exists(), "reached by a link");
        }
        sweep(folder, SystemTime::now() + FILE_LIFE);
        assert!(!file.exists());
    }
}
