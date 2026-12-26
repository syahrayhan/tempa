//! Read aloud with a cloud voice, as in T3 Code: what each service is asked, how a reply is
//! cut into requests, and when each of its words is spoken. A request goes through `curl` as
//! dictation's does, with the key on standard input only and no redirect followed.

use std::path::Path;
use std::process::Command;
use std::sync::{MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::cloud::base64_decode;
use super::{CloudKind, scope};
use crate::engine::Engine;
use crate::text_generation::run::{self, RunDir, quoted};

/// The services that read replies, in T3's order.
pub const READ_CLOUDS: [CloudKind; 3] =
    [CloudKind::Xai, CloudKind::OpenRouter, CloudKind::ElevenLabs];

/// One request speaks at most this much, in UTF-16 units.
const PIECE_LIMIT: usize = 1000;
/// Longer lead-ins delay the word picked by more speech than they are worth.
const MAX_LEAD_IN: usize = 400;
const SPEECH_BYTES: u64 = 32 * 1024 * 1024;
const SPEECH_TIME: Duration = Duration::from_secs(120);
const CATALOG_TIME: Duration = Duration::from_secs(10);
/// How long OpenRouter's list is kept, as T3 does: a blank model or voice needs it each time.
const CATALOG_KEPT: Duration = Duration::from_secs(10 * 60);
/// ElevenLabs' library voices list every language, so 100 can pass 1 MiB.
const ELEVENLABS_CATALOG_BYTES: u64 = 4 * 1024 * 1024;
const CATALOG_BYTES: u64 = 1024 * 1024;
const XAI_RATE: u32 = 24_000;
const ELEVENLABS_MODEL: &str = "eleven_multilingual_v2";
/// George, a premade voice every account has.
const ELEVENLABS_VOICE: &str = "JBFqnCBsd6RMkjVDRZzb";
const OPENROUTER_MODEL: &str = "qwen/qwen-audio-3.0-tts-flash";

/// What read aloud calls the service.
pub fn read_label(kind: CloudKind) -> &'static str {
    match kind {
        CloudKind::Xai => "Grok TTS",
        other => other.label(),
    }
}

/// The company that runs it and bills for it.
pub fn read_company(kind: CloudKind) -> &'static str {
    match kind {
        CloudKind::Xai => "xAI",
        other => other.label(),
    }
}

/// A word of the text sent, in bytes, and when it is spoken in seconds of its audio.
#[derive(Clone, Debug, PartialEq)]
pub struct SpokenWord {
    pub start: usize,
    pub end: usize,
    pub from: f64,
    pub to: f64,
}

/// A request to a speech service. Only the key is secret, and it is not readable.
pub struct SpeechRequest {
    pub kind: CloudKind,
    pub url: String,
    /// JSON to post; none for a GET.
    pub body: Option<String>,
    key: String,
    timeout: Duration,
    limit: u64,
}

pub struct SpeechReply {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

impl SpeechRequest {
    fn new(kind: CloudKind, url: String, key: String, body: Option<Value>) -> Self {
        let speech = body.is_some();
        let catalog = match kind {
            CloudKind::ElevenLabs => ELEVENLABS_CATALOG_BYTES,
            _ => CATALOG_BYTES,
        };
        Self {
            kind,
            url,
            body: body.map(|body| body.to_string()),
            key,
            timeout: if speech { SPEECH_TIME } else { CATALOG_TIME },
            limit: if speech { SPEECH_BYTES } else { catalog },
        }
    }

    /// The command, and the config it reads on standard input: everything that must not show
    /// on the command line.
    fn command(&self, body: Option<&Path>) -> (Command, String) {
        let mut command = Command::new(if Path::new("/usr/bin/curl").is_file() {
            "/usr/bin/curl"
        } else {
            "curl"
        });
        // `-q` first: no user curlrc. Redirects are never followed.
        command.args(["-q", "--silent", "--globoff", "--proto", "=https"]);
        command.args(["--max-time", &self.timeout.as_secs().to_string()]);
        command.args(["--max-filesize", &self.limit.to_string()]);
        command.args(["--write-out", "\n%{content_type}\n%{http_code}"]);
        command.args(["--config", "-"]);
        let mut config = format!("url = {}\n", quoted(&self.url));
        let mut header = |text: String| config.push_str(&format!("header = {}\n", quoted(&text)));
        if !self.key.is_empty() {
            header(if self.kind == CloudKind::ElevenLabs {
                format!("xi-api-key: {}", self.key)
            } else {
                format!("Authorization: Bearer {}", self.key)
            });
        }
        if let Some(body) = body {
            header("Content-Type: application/json".to_owned());
            config.push_str(&format!(
                "data-binary = {}\n",
                quoted(&format!("@{}", body.display()))
            ));
        }
        (command, config)
    }

    /// Sends it. Blocks; stops when `perihelion_git::cancellable` says so.
    pub fn send(&self, root: &Path) -> Result<SpeechReply, String> {
        let label = read_label(self.kind);
        if self.key.chars().any(char::is_control) {
            return Err("The API key has characters that can't be sent.".to_owned());
        }
        let dir = self.body.is_some().then(|| RunDir::new(root)).transpose()?;
        let file = match (&dir, &self.body) {
            (Some(dir), Some(body)) => Some(dir.write("speech.json", body.as_bytes())?),
            _ => None,
        };
        let (mut command, config) = self.command(file.as_deref());
        let config = Some(config.into_bytes());
        // Room for the two lines `--write-out` adds.
        let out = run::run(label, &mut command, config, self.timeout, self.limit + 512)?;
        if !out.status.success() {
            return Err(unavailable(self.kind));
        }
        reply(out.stdout).ok_or_else(|| unavailable(self.kind))
    }
}

/// What `curl` printed: the body, then the content type and the status on lines of their own.
fn reply(mut out: Vec<u8>) -> Option<SpeechReply> {
    let mut line = || {
        let at = out.iter().rposition(|byte| *byte == b'\n')?;
        let tail = String::from_utf8_lossy(&out[at + 1..]).into_owned();
        out.truncate(at);
        Some(tail)
    };
    let status = line()?.trim().parse().ok()?;
    let content_type = line()?;
    Some(SpeechReply {
        status,
        content_type,
        body: out,
    })
}

fn unavailable(kind: CloudKind) -> String {
    format!(
        "{} could not generate speech. Try again later.",
        read_label(kind)
    )
}

/// The body of a reply that succeeded, or T3's kind of message. Nothing the service said is
/// repeated, which could quote the key.
fn checked(kind: CloudKind, reply: SpeechReply) -> Result<SpeechReply, String> {
    let label = read_label(kind);
    match reply.status {
        200..300 => Ok(reply),
        401 | 403 => Err(format!(
            "{label} rejected the API key. Check its permissions and billing."
        )),
        429 => Err(format!("{label} reached a usage limit. Try again later.")),
        _ => Err(unavailable(kind)),
    }
}

/// How requests leave: [`SpeechRequest::send`], or a test's stand-in.
pub type Sender<'a> = dyn Fn(&SpeechRequest) -> Result<SpeechReply, String> + 'a;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpeechModel {
    pub id: String,
    pub name: String,
    /// Ids and the names to show for them.
    pub voices: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpeechCatalog {
    pub default_model: String,
    pub models: Vec<SpeechModel>,
}

/// The model and voice that are asked for, with the provider's defaults for blank ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Voice {
    pub kind: CloudKind,
    pub model: String,
    pub voice: String,
    /// An ISO 639-1 code, or blank.
    pub language: String,
}

/// One piece of speech: MP3 or WAV, with the words the service timed. None for one that times
/// none; [`estimated_words`] spreads them over the audio then.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Speech {
    pub audio: Vec<u8>,
    pub words: Vec<SpokenWord>,
    /// The speed, in hundredths, the audio was spoken at.
    pub speed: u16,
}

impl Engine {
    /// The service that reads replies, `None` for the system voice. A policy that fixes
    /// whether replies are read, and no service, keeps them on this computer.
    pub fn read_cloud(&self, voice: &super::VoiceSettings) -> Option<CloudKind> {
        let kind = voice.read_cloud.filter(|k| READ_CLOUDS.contains(k))?;
        if self.managed_policy().is_some_and(|policy| {
            policy.locks("voice.read_aloud") && !policy.locks("voice.read_cloud")
        }) {
            return None;
        }
        voice.read_aloud.then_some(kind)
    }

    fn speech_key(&self, kind: CloudKind) -> Result<String, String> {
        let missing = || format!("Add your {} API key in Settings → Voice.", read_label(kind));
        let voice = self.settings().map_err(|e| e.to_string())?.voice;
        let service = voice.service(kind).ok_or_else(missing)?;
        let company = read_company(kind);
        self.load_vars(&scope(kind), &service.key)
            .map_err(|_| {
                format!("Couldn't read the {company} API key. No text was sent to {company}.")
            })?
            .pop()
            .map(|(_, value)| value)
            .filter(|key| !key.is_empty())
            .ok_or_else(missing)
    }

    fn send_speech(&self, request: SpeechRequest, send: &Sender) -> Result<SpeechReply, String> {
        checked(request.kind, send(&request)?)
    }

    /// Where request bodies are written while `curl` reads them.
    pub fn speech_dir(&self) -> std::path::PathBuf {
        self.inner.data_dir.join("text-generation")
    }

    fn speech_models(&self) -> MutexGuard<'_, Option<(Instant, SpeechCatalog)>> {
        (self.inner.speech_models.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    fn kept_models(&self) -> Option<SpeechCatalog> {
        (self.speech_models().as_ref())
            .filter(|(at, _)| at.elapsed() < CATALOG_KEPT)
            .map(|(_, catalog)| catalog.clone())
    }

    /// The models and voices of `kind`, as its API lists them.
    pub fn speech_catalog(&self, kind: CloudKind, send: &Sender) -> Result<SpeechCatalog, String> {
        let get = |url: &str, key: String| {
            self.send_speech(SpeechRequest::new(kind, url.to_owned(), key, None), send)
                .and_then(|reply| {
                    serde_json::from_slice::<Value>(&reply.body).map_err(|_| unavailable(kind))
                })
        };
        let catalog = match kind {
            CloudKind::ElevenLabs => {
                let key = self.speech_key(kind)?;
                let models = get("https://api.elevenlabs.io/v1/models", key.clone())?;
                let voices = get("https://api.elevenlabs.io/v2/voices?page_size=100", key)?;
                elevenlabs_catalog(&models, &voices)
            }
            CloudKind::Xai => {
                let key = self.speech_key(kind)?;
                xai_catalog(&get("https://api.x.ai/v1/tts/voices", key)?)
            }
            // Its list is public, so no key goes with it.
            CloudKind::OpenRouter => {
                if let Some(catalog) = self.kept_models() {
                    return Ok(catalog);
                }
                let listed = openrouter_catalog(&get(
                    "https://openrouter.ai/api/v1/models?output_modalities=speech",
                    String::new(),
                )?);
                if let Some(catalog) = &listed {
                    *self.speech_models() = Some((Instant::now(), catalog.clone()));
                }
                listed
            }
            _ => None,
        };
        catalog.ok_or_else(|| unavailable(kind))
    }

    /// The saved model and voice, with defaults for blank ones; OpenRouter's come from its
    /// list, which is asked for only then.
    pub fn speech_voice(
        &self,
        kind: CloudKind,
        settings: &super::VoiceSettings,
        send: &Sender,
    ) -> Result<Voice, String> {
        let (mut model, mut voice) = (settings.read_model.clone(), settings.read_voice.clone());
        match kind {
            CloudKind::ElevenLabs => {
                if model.is_empty() {
                    ELEVENLABS_MODEL.clone_into(&mut model);
                }
                if voice.is_empty() {
                    ELEVENLABS_VOICE.clone_into(&mut voice);
                }
            }
            CloudKind::Xai => {
                "grok-tts".clone_into(&mut model);
                if voice.is_empty() {
                    "eve".clone_into(&mut voice);
                }
            }
            _ => {
                if model.is_empty() || voice.is_empty() {
                    // Without a model and a list there is nothing to ask for.
                    let catalog = self.speech_catalog(kind, send)?;
                    if model.is_empty() {
                        model = catalog.default_model;
                    }
                    if voice.is_empty() {
                        voice = (catalog.models.iter())
                            .find(|m| m.id == model)
                            .and_then(|m| m.voices.first())
                            .map_or_else(String::new, |v| v.0.clone());
                    }
                }
                if model.is_empty() {
                    return Err(format!(
                        "Choose an available {} speech model in Settings → Voice.",
                        read_label(kind)
                    ));
                }
            }
        }
        Ok(Voice {
            kind,
            model,
            voice,
            language: settings.language.clone(),
        })
    }

    /// `text` spoken. `speed` is in hundredths; only Grok TTS applies it itself.
    pub fn speech(
        &self,
        voice: &Voice,
        speed: u16,
        text: &str,
        send: &Sender,
    ) -> Result<Speech, String> {
        let kind = voice.kind;
        let key = self.speech_key(kind)?;
        let (url, body) = speech_request(voice, speed, text);
        let reply = self.send_speech(SpeechRequest::new(kind, url, key, Some(body)), send)?;
        let speech = match kind {
            CloudKind::ElevenLabs => timed_speech(text, &reply.body),
            CloudKind::Xai => wav_of(&reply.body, XAI_RATE, 1).map(|audio| Speech {
                audio,
                speed,
                ..Speech::default()
            }),
            _ => audio_speech(reply),
        };
        speech.ok_or_else(|| unavailable(kind))
    }
}

/// The address and body of a synthesis.
fn speech_request(voice: &Voice, speed: u16, text: &str) -> (String, Value) {
    match voice.kind {
        CloudKind::Xai => {
            let language = match voice.language.as_str() {
                "" => "auto",
                code => code,
            };
            (
                "https://api.x.ai/v1/tts".to_owned(),
                json!({
                    "text": text,
                    "voice_id": voice.voice,
                    "language": language,
                    "speed": f64::from(speed) / 100.,
                    "output_format": { "codec": "pcm", "sample_rate": XAI_RATE },
                }),
            )
        }
        CloudKind::ElevenLabs => (
            format!(
                "https://api.elevenlabs.io/v1/text-to-speech/{}/stream/with-timestamps?output_format=mp3_44100_64",
                encoded(&voice.voice)
            ),
            json!({ "text": text, "model_id": voice.model }),
        ),
        _ => {
            let mut body = json!({
                "input": text,
                "model": voice.model,
                "response_format": "pcm",
            });
            if !voice.voice.is_empty() {
                body["voice"] = voice.voice.as_str().into();
            }
            ("https://openrouter.ai/api/v1/audio/speech".to_owned(), body)
        }
    }
}

/// `text` as one segment of a URL's path.
fn encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// 16-bit little-endian `pcm` as a WAV file.
fn wav_of(pcm: &[u8], rate: u32, channels: u16) -> Option<Vec<u8>> {
    let block = channels.checked_mul(2)?;
    let pcm = &pcm[..pcm.len() - pcm.len() % usize::from(block.max(2))];
    let length = u32::try_from(pcm.len()).ok()?;
    if pcm.is_empty() || !(8_000..=192_000).contains(&rate) || !(1..=2).contains(&channels) {
        return None;
    }
    let mut out = Vec::with_capacity(pcm.len() + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&length.checked_add(36)?.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    out.extend_from_slice(&block.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(pcm);
    Some(out)
}

/// OpenRouter's audio: raw PCM at the rate its content type names, or already encoded.
fn audio_speech(reply: SpeechReply) -> Option<Speech> {
    let content_type = reply.content_type.to_ascii_lowercase();
    let mut parts = content_type.split(';').map(str::trim);
    let audio = match parts.next()? {
        "audio/pcm" | "audio/l16" => {
            let (mut rate, mut channels) = (24_000, 1);
            for part in parts {
                match part.split_once('=') {
                    Some(("rate", value)) => rate = value.trim().parse().ok()?,
                    Some(("channels", value)) => channels = value.trim().parse().ok()?,
                    _ => {}
                }
            }
            wav_of(&reply.body, rate, channels)?
        }
        _ => reply.body,
    };
    (!audio.is_empty()).then_some(Speech {
        audio,
        words: Vec::new(),
        speed: 100,
    })
}

/// ElevenLabs' answer: a JSON object per line, with audio and when its characters are spoken.
fn timed_speech(text: &str, body: &[u8]) -> Option<Speech> {
    let mut audio = Vec::new();
    let mut aligned = Aligned::default();
    for line in std::str::from_utf8(body).ok()?.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let chunk: Value = serde_json::from_str(line).ok()?;
        if let Some(part) = chunk["audio_base64"].as_str() {
            audio.extend(base64_decode(part)?);
        }
        aligned.push(text, &chunk["alignment"]);
    }
    (!audio.is_empty()).then(|| Speech {
        audio,
        words: aligned.end(text),
        speed: 100,
    })
}

/// Turns character alignment into words, as T3's `alignedWords`. Once the characters stop
/// matching the text no more words come: a wrong highlight is worse than none.
#[derive(Default)]
struct Aligned {
    offset: usize,
    lost: bool,
    open: Option<SpokenWord>,
    voiced: bool,
    words: Vec<SpokenWord>,
}

impl Aligned {
    fn close(&mut self) {
        // Emoji are aligned with no duration because they are not spoken.
        if let Some(word) = self.open.take()
            && self.voiced
        {
            self.words.push(word);
        }
        self.voiced = false;
    }

    fn push(&mut self, text: &str, alignment: &Value) {
        let list = |name: &str| alignment[name].as_array();
        let (Some(characters), Some(starts), Some(ends)) = (
            list("characters"),
            list("character_start_times_seconds"),
            list("character_end_times_seconds"),
        ) else {
            return;
        };
        for (ix, character) in characters.iter().enumerate() {
            if self.lost {
                return;
            }
            let time = |list: &[Value]| list.get(ix).and_then(Value::as_f64);
            let (Some(character), Some(from), Some(to)) =
                (character.as_str(), time(starts), time(ends))
            else {
                return self.lose();
            };
            if !text[self.offset..].starts_with(character) {
                return self.lose();
            }
            if character.chars().all(char::is_whitespace) {
                self.close();
            } else {
                let end = self.offset + character.len();
                match &mut self.open {
                    Some(word) => {
                        word.end = end;
                        if !self.voiced {
                            word.from = from;
                        }
                        if to != from {
                            word.to = to;
                        }
                    }
                    None => {
                        self.open = Some(SpokenWord {
                            start: self.offset,
                            end,
                            from,
                            to,
                        });
                    }
                }
                self.voiced |= to > from;
            }
            self.offset += character.len();
        }
    }

    fn lose(&mut self) {
        self.lost = true;
        self.open = None;
    }

    fn end(mut self, text: &str) -> Vec<SpokenWord> {
        if !self.lost && self.offset == text.len() {
            self.close();
        }
        self.words
    }
}

fn named(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn elevenlabs_catalog(models: &Value, voices: &Value) -> Option<SpeechCatalog> {
    let voices: Vec<(String, String)> = voices["voices"]
        .as_array()?
        .iter()
        .filter_map(|voice| {
            let id = named(&voice["voice_id"])?;
            let name = named(&voice["name"]).unwrap_or_else(|| id.clone());
            Some((id, name))
        })
        .collect();
    let models = models
        .as_array()?
        .iter()
        .filter(|model| model["can_do_text_to_speech"] != Value::Bool(false))
        .filter_map(|model| {
            let id = named(&model["model_id"])?;
            Some(SpeechModel {
                name: named(&model["name"]).unwrap_or_else(|| id.clone()),
                id,
                voices: voices.clone(),
            })
        })
        .collect();
    Some(SpeechCatalog {
        default_model: ELEVENLABS_MODEL.to_owned(),
        models,
    })
}

fn xai_catalog(reply: &Value) -> Option<SpeechCatalog> {
    let voices = reply["voices"]
        .as_array()?
        .iter()
        .filter_map(|voice| named(&voice["voice_id"]))
        .map(|id| (id.clone(), id))
        .collect();
    Some(SpeechCatalog {
        default_model: "grok-tts".to_owned(),
        models: vec![SpeechModel {
            id: "grok-tts".to_owned(),
            name: "Grok TTS".to_owned(),
            voices,
        }],
    })
}

fn openrouter_catalog(reply: &Value) -> Option<SpeechCatalog> {
    let models: Vec<SpeechModel> = reply["data"]
        .as_array()?
        .iter()
        .filter_map(|model| {
            let id = named(&model["id"])?;
            let voices = model["supported_voices"].as_array();
            Some(SpeechModel {
                name: named(&model["name"]).unwrap_or_else(|| id.clone()),
                id,
                voices: (voices.into_iter().flatten())
                    .filter_map(named)
                    .map(|voice| (voice.clone(), voice))
                    .collect(),
            })
        })
        .collect();
    let default_model = if models.iter().any(|m| m.id == OPENROUTER_MODEL) {
        OPENROUTER_MODEL.to_owned()
    } else {
        models.first().map(|m| m.id.clone()).unwrap_or_default()
    };
    Some(SpeechCatalog {
        default_model,
        models,
    })
}

// ----- Cutting and timing, as T3's `readAloud` helpers ------------------------

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Whether `c` closes a quote or a bracket after a sentence's last mark.
fn closes(c: char) -> bool {
    "\"'”’“)]）」』»".contains(c)
}

/// Where the sentences of `text` end: the byte after the mark and what closes it, and whether
/// speech can restart there. A Chinese, Japanese or Arabic mark needs no space after it.
fn sentence_ends(text: &str) -> impl Iterator<Item = usize> + '_ {
    text.char_indices().filter_map(move |(at, mark)| {
        let wide = matches!(mark, '。' | '！' | '？' | '؟');
        if !wide && !matches!(mark, '.' | '!' | '?' | '۔' | '।' | '॥') {
            return None;
        }
        let rest = &text[at + mark.len_utf8()..];
        let after = rest.trim_start_matches(closes);
        (wide || after.starts_with(char::is_whitespace)).then(|| text.len() - after.len())
    })
}

/// `text` cut into the pieces that are asked for one by one, at sentence ends where it can.
/// Each comes with where it starts.
pub fn speech_pieces(text: &str) -> Vec<(usize, &str)> {
    let mut pieces = Vec::new();
    let mut at = text.len() - text.trim_start().len();
    let mut rest = text.trim();
    // Only the next piece's worth is looked at, so a long reply takes no longer per piece.
    loop {
        // The first byte past the limit, and the one after it, which can end a sentence.
        let mut seen = 0;
        let mut past = rest.char_indices().skip_while(|(_, c)| {
            seen += c.len_utf16();
            seen <= PIECE_LIMIT
        });
        let Some((limit, _)) = past.next() else {
            break;
        };
        let window = &rest[..past.next().map_or(rest.len(), |(ix, _)| ix)];
        let cut = sentence_ends(window)
            .take_while(|end| *end <= limit)
            .last()
            .or_else(|| rest[..limit].rfind(' ').filter(|space| *space > 0))
            .unwrap_or(limit);
        pieces.push((at, rest[..cut].trim_end()));
        let next = &rest[cut..];
        rest = next.trim_start();
        at += cut + next.len() - rest.len();
    }
    if !rest.is_empty() {
        pieces.push((at, rest));
    }
    pieces
}

/// Where to start speech that is to be heard from `at`: the start of its sentence, so the
/// voice reads the word in context, unless that sentence runs too long before it.
pub fn sentence_start(text: &str, at: usize) -> usize {
    let prefix = &text[..at.min(text.len())];
    let line = prefix.rfind('\n').map_or(0, |ix| ix + 1);
    let start = sentence_ends(prefix)
        .last()
        .map_or(0, |end| prefix.len() - prefix[end..].trim_start().len())
        .max(line);
    if units(&prefix[start..]) > MAX_LEAD_IN {
        at
    } else {
        start
    }
}

/// Where the spoken word holding byte `at` starts, as T3's `spokenWordAt`: words part at
/// spaces, and after a Chinese, Japanese or Arabic sentence end, which no space may follow.
pub fn spoken_word_start(text: &str, at: usize) -> usize {
    let at = at.min(text.len());
    let at = text.len() - text[at..].trim_start().len();
    let start = (text[..at].char_indices().rfind(|(_, c)| c.is_whitespace()))
        .map_or(0, |(ix, c)| ix + c.len_utf8());
    start + sentence_ends(&text[start..at]).last().unwrap_or(0)
}

/// The words of `text` spread over `seconds` of audio by length, with longer pauses after
/// punctuation.
pub fn estimated_words(text: &str, seconds: f64) -> Vec<SpokenWord> {
    let words: Vec<(&str, usize)> = text
        .split_whitespace()
        .map(|word| {
            let pause = match word.chars().last() {
                Some('.' | '!' | '?' | '。' | '！' | '？') => 4,
                Some(',' | ';' | ':' | '，' | '、' | '；' | '：') => 2,
                _ => 0,
            };
            (word, units(word) + 1 + pause)
        })
        .collect();
    let total = words.iter().map(|(_, weight)| weight).sum::<usize>().max(1);
    let time = |weight: usize| weight as f64 / total as f64 * seconds;
    let mut elapsed = 0;
    words
        .into_iter()
        .map(|(word, weight)| {
            let start = word.as_ptr() as usize - text.as_ptr() as usize;
            let from = time(elapsed);
            elapsed += weight;
            SpokenWord {
                start,
                end: start + word.len(),
                from,
                to: time(elapsed),
            }
        })
        .collect()
}

// A seek to a word's start can land up to an MP3 frame before it.
const WORD_START_TOLERANCE: f64 = 0.06;

/// The word being spoken at `seconds`: the last one started.
pub fn word_at(words: &[SpokenWord], seconds: f64) -> Option<&SpokenWord> {
    let at = words.partition_point(|word| word.from <= seconds + WORD_START_TOLERANCE);
    words.get(at.checked_sub(1)?)
}

#[cfg(test)]
mod tests;
