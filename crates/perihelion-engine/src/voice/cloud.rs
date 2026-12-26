//! One recording sent to the service the user picked, through `curl`. The key
//! goes in the config on standard input, so it is never on a command line or on
//! disk. The audio then needs a file: a private one, removed with the request.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use super::CloudKind;
use crate::text_generation::run::{self, RunDir, brief, quoted};

const TIMEOUT: Duration = Duration::from_secs(120);
const REPLY_BYTES: u64 = 1024 * 1024;

/// The address of a custom service: `https` only, since it gets audio.
pub(super) fn base_url(url: &str) -> Result<String, String> {
    let url = run::base_url(url)?;
    if url.starts_with("https://") {
        Ok(url)
    } else {
        Err("Enter a base URL that starts with https://.".to_owned())
    }
}

pub(super) struct Request<'a> {
    pub kind: CloudKind,
    pub base_url: &'a str,
    pub model: &'a str,
    pub key: &'a str,
    pub language: &'a str,
    pub translate: bool,
    /// Fillers and silence are options of Grok's own.
    pub keep_fillers: bool,
    pub silence_filtering: bool,
    pub terms: &'a [String],
}

impl Request<'_> {
    /// The address, the content type and the body.
    pub(super) fn parts(&self, wav: &[u8]) -> (String, String, Vec<u8>) {
        if self.kind == CloudKind::OpenRouter {
            let mut body = json!({
                "model": self.model,
                "input_audio": { "data": base64_encode(wav), "format": "wav" },
                "provider": { "zdr": true },
            });
            if !self.language.is_empty() {
                body["language"] = self.language.into();
            }
            return (
                format!("{}/audio/transcriptions", self.base_url),
                "application/json".to_owned(),
                body.to_string().into_bytes(),
            );
        }
        // Only the models of the Whisper family answer on the translation route.
        let model = match (self.kind, self.translate) {
            (CloudKind::OpenAi, true) => "whisper-1",
            _ => self.model,
        };
        let eleven = self.kind == CloudKind::ElevenLabs;
        let mut fields = vec![(if eleven { "model_id" } else { "model" }, model)];
        if !self.translate && !self.language.is_empty() {
            let name = match self.kind {
                CloudKind::OpenAi => "languages[]",
                CloudKind::ElevenLabs => "language_code",
                _ => "language",
            };
            fields.push((name, self.language));
        }
        if eleven {
            fields.extend(self.terms.iter().map(|t| ("keyterms", t.as_str())));
            fields.push(("tag_audio_events", "false"));
        } else if self.kind == CloudKind::OpenAi && !self.translate {
            fields.extend(self.terms.iter().map(|t| ("keywords[]", t.as_str())));
        } else if self.kind == CloudKind::Xai {
            fields.extend(self.terms.iter().map(|t| ("keyterm", t.as_str())));
            if !self.language.is_empty() {
                fields.push(("format", "true"));
            }
            let fillers = if self.keep_fillers { "true" } else { "false" };
            fields.push(("filler_words", fillers));
            if !self.silence_filtering {
                fields.push(("vad_threshold", "0"));
            }
        }
        let boundary = format!("perihelion-{}", uuid::Uuid::now_v7().simple());
        let mut body = Vec::new();
        for (name, value) in fields {
            let value = value.replace(['\r', '\n'], " ");
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(wav);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let route = if eleven {
            "speech-to-text"
        } else if self.kind == CloudKind::Xai {
            // It reads nothing that follows the file, which is why that is last.
            "stt"
        } else if self.translate {
            "audio/translations"
        } else {
            "audio/transcriptions"
        };
        (
            format!("{}/{route}", self.base_url),
            format!("multipart/form-data; boundary={boundary}"),
            body,
        )
    }

    /// The command, and the config it reads on standard input: everything
    /// that must not show on the command line. `--variable` would need curl
    /// 8.3, newer than what macOS 13 has.
    pub(super) fn command(&self, url: &str, content_type: &str, body: &Path) -> (Command, String) {
        let mut command = Command::new(if Path::new("/usr/bin/curl").is_file() {
            "/usr/bin/curl"
        } else {
            "curl"
        });
        // `-q` first: no user curlrc. Redirects are never followed.
        command.args(["-q", "--silent", "--globoff", "--proto", "=https"]);
        command.args(["--max-time", &TIMEOUT.as_secs().to_string()]);
        command.args(["--max-filesize", &REPLY_BYTES.to_string()]);
        command.args(["--write-out", "\n%{http_code}"]);
        command.args(["--config", "-"]);
        let mut config = format!("url = {}\n", quoted(url));
        let mut header = |text: String| config.push_str(&format!("header = {}\n", quoted(&text)));
        header(format!("Content-Type: {content_type}"));
        if !self.key.is_empty() {
            header(if self.kind == CloudKind::ElevenLabs {
                format!("xi-api-key: {}", self.key)
            } else {
                format!("Authorization: Bearer {}", self.key)
            });
        }
        config.push_str(&format!(
            "data-binary = {}\n",
            quoted(&format!("@{}", body.display()))
        ));
        (command, config)
    }

    /// The words heard, or why there are none. Never quotes the key.
    pub(super) fn send(&self, root: &Path, wav: &[u8]) -> Result<String, String> {
        let label = self.kind.label();
        if self.key.chars().any(char::is_control) {
            return Err("The API key has characters that can't be sent.".to_owned());
        }
        let (url, content_type, body) = self.parts(wav);
        let dir = RunDir::new(root)?;
        let file = dir.write("audio.body", &body)?;
        let (mut command, config) = self.command(&url, &content_type, &file);
        let config = Some(config.into_bytes());
        let out = run::run(label, &mut command, config, TIMEOUT, REPLY_BYTES)?;
        if !out.status.success() {
            return Err(format!(
                "Couldn't reach {label}. Check the address and your connection."
            ));
        }
        self.read(&String::from_utf8_lossy(&out.stdout))
    }

    /// Reads what `curl` printed: the reply, then the status on its own line.
    pub(super) fn read(&self, output: &str) -> Result<String, String> {
        let label = self.kind.label();
        let (body, status) = output.rsplit_once('\n').unwrap_or(("", output));
        let reply: Option<Value> = serde_json::from_str(body).ok();
        let status: u16 = status.trim().parse().unwrap_or(0);
        let reason = match status {
            200..300 => {
                return reply
                    .as_ref()
                    .and_then(|r| r["text"].as_str())
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{label} returned a reply Perihelion couldn't read."));
            }
            401 | 403 => format!(
                "{label} rejected this API key. Check its permissions and billing in Settings → Voice."
            ),
            429 => format!(
                "{label} reached a usage limit. Check the account's quota or try again later."
            ),
            404 => format!(
                "The chosen model isn’t available on {label}. Choose another model in Settings → Voice."
            ),
            _ => format!("{label} couldn’t transcribe this recording. Try again later."),
        };
        let mut said = reply
            .as_ref()
            .and_then(|r| r["error"]["message"].as_str())
            .unwrap_or_default()
            .to_owned();
        // Hidden before the cut, which could otherwise leave a part of it.
        if !self.key.is_empty() {
            said = said.replace(self.key, "***");
        }
        match brief(&said) {
            said if said.is_empty() => Err(reason),
            said => Err(format!("{reason} ({said})")),
        }
    }
}

/// Standard base64 (RFC 4648, padded).
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, byte)| {
            acc | u32::from(*byte) << (16 - 8 * i)
        });
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Base64 back into bytes, URL alphabet included; `None` for anything else.
pub(crate) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let (mut bytes, mut held, mut bits) = (Vec::with_capacity(text.len() / 4 * 3), 0u32, 0);
    for byte in text.bytes() {
        let six = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        held = (held << 6 | u32::from(six)) & 0xFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits) as u8);
        }
    }
    Some(bytes)
}
