//! Settings → Voice: where dictated audio is turned into text, and how.

use std::cell::Cell;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{ButtonVariant, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, Subscription, Window, div, px,
};
use perihelion_engine::{
    Access, Capture, CloudKind, CustomWord, Destination, MAX_WORDS, Microphone, READ_CLOUDS,
    SAMPLE_RATE, ShortcutMode, pick_microphone, read_company, wav,
};

use super::managed_note;
use super::pages::SettingsTab;
use super::{
    Group, Look, Sections, SettingsEvent, SettingsView, labeled_field, read_text, setting_row,
};
use crate::motion::Button;
use crate::voice::{self, Sound};

mod read_aloud;

/// Spoken languages offered besides auto, by ISO 639-1 code.
const LANGUAGES: [(&str, &str); 20] = [
    ("", "Auto"),
    ("ar", "Arabic"),
    ("zh", "Chinese"),
    ("nl", "Dutch"),
    ("en", "English"),
    ("fr", "French"),
    ("de", "German"),
    ("hi", "Hindi"),
    ("id", "Indonesian"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ru", "Russian"),
    ("es", "Spanish"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("vi", "Vietnamese"),
];

const TEST_SAMPLES: usize = SAMPLE_RATE as usize * 10;
const TICK: Duration = Duration::from_millis(100);
const MICROPHONE_OFF: &str = "Microphone access is off.";
const TEST_TIME: Duration = Duration::from_secs(10);

/// The microphone test: ten seconds held in memory, then played back, or
/// transcribed when it is the model that is being tried.
#[derive(Default)]
enum MicTest {
    #[default]
    Idle,
    Starting,
    Recording {
        capture: Box<dyn Capture>,
        samples: Vec<i16>,
        /// The test ends by the clock too: a device may deliver nothing.
        since: std::time::Instant,
    },
    Playing(Box<dyn Sound>),
    Transcribing,
}

/// The fields that add a dictionary entry.
struct WordForm {
    term: Entity<InputState>,
    aliases: Entity<InputState>,
}

impl WordForm {
    fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        Self {
            term: cx.new(|cx| InputState::new(window, cx).placeholder("Term")),
            aliases: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Often heard as (comma separated)")
            }),
        }
    }
}

/// What the page's forms hold.
pub(super) struct VoicePanel {
    /// The service whose form is open.
    editing: Option<CloudKind>,
    key: Entity<InputState>,
    model: Entity<InputState>,
    base_url: Entity<InputState>,
    saving: bool,
    error: Option<SharedString>,
    /// Personal, then project.
    words: [WordForm; 2],
    instructions: Entity<TextareaState>,
    cue: Entity<InputState>,
    _saves: [Subscription; 2],
    connected: Vec<Microphone>,
    test: MicTest,
    /// The test under way is "Test model".
    model_test: bool,
    /// What "Test model" heard, or why it heard nothing.
    heard: Option<SharedString>,
    /// macOS refused the microphone to the last test.
    denied: bool,
    /// Counts tests, so a stopped one's late steps are dropped.
    tests: u64,
    /// Counts draws of this page, so a test stops once it is no longer shown.
    drawn: Cell<u64>,
    read: read_aloud::ReadPanel,
}

impl VoicePanel {
    pub(super) fn new(
        settings: &perihelion_engine::AppSettings,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Self {
        let instructions = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("Fix punctuation, numbers, lists, and spoken corrections.")
        });
        let cue = cx.new(|cx| InputState::new(window, cx).placeholder("sorry"));
        instructions.update(cx, |input, cx| {
            input.set_value(settings.voice.cleanup_instructions.clone(), window, cx)
        });
        cue.update(cx, |input, cx| {
            input.set_value(settings.voice.correction_cue.clone(), window, cx)
        });
        let saves = [
            cx.subscribe(&instructions, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().to_string();
                    this.set(cx, |s| s.voice.cleanup_instructions = value);
                }
            }),
            cx.subscribe(&cue, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = read_text(&input, cx);
                    this.set(cx, |s| s.voice.correction_cue = value);
                }
            }),
        ];
        Self {
            editing: None,
            key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Enter API key")
            }),
            model: cx.new(|cx| InputState::new(window, cx)),
            base_url: cx.new(|cx| InputState::new(window, cx).placeholder("https://")),
            saving: false,
            error: None,
            words: [WordForm::new(window, cx), WordForm::new(window, cx)],
            instructions,
            cue,
            _saves: saves,
            connected: Vec::new(),
            test: MicTest::Idle,
            model_test: false,
            heard: None,
            denied: false,
            tests: 0,
            drawn: Cell::new(0),
            read: read_aloud::ReadPanel::new(settings, window, cx),
        }
    }

    /// Whether a form holds something not saved.
    pub(super) fn unfinished(&self, cx: &gpui_kit::App) -> bool {
        let open = self.editing.is_some() || self.read.asking.is_some();
        self.saving || (open && !read_text(&self.key, cx).is_empty())
    }
}

impl SettingsView {
    pub(crate) fn show_voice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select_tab(SettingsTab::Voice, window, cx);
    }

    /// Takes over what the engine saved, keeping other unsaved edits.
    fn voice_changed(&mut self, cx: &mut Context<Self>) {
        match self.engine.settings() {
            Ok(written) => {
                for settings in [&mut self.settings, &mut self.saved_settings] {
                    settings.voice = written.voice.clone();
                }
                cx.emit(SettingsEvent::SettingsChanged(Box::new(
                    self.settings.clone(),
                )));
            }
            Err(error) => self.notice = Some(error.to_string().into()),
        }
        cx.notify();
    }

    fn edit_service(&mut self, kind: CloudKind, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.settings.voice.service(kind);
        let model = saved
            .map_or(kind.default_model(), |s| s.model.as_str())
            .to_owned();
        let base_url = saved.map(|s| s.base_url.clone()).unwrap_or_default();
        let panel = &mut self.voice;
        panel.read.asking = None;
        panel.editing = Some(kind);
        panel.error = None;
        for (input, value) in [
            (&panel.key, String::new()),
            (&panel.model, model),
            (&panel.base_url, base_url),
        ] {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        cx.notify();
    }

    /// Removes a key once that is confirmed: dictation and read aloud share it.
    fn ask_remove_key(&mut self, kind: CloudKind, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        let company = read_company(kind);
        let uses = if READ_CLOUDS.contains(&kind) {
            "dictation or read aloud"
        } else {
            "dictation"
        };
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let view = view.clone();
            alert
                .title(format!("Remove the {company} key?"))
                .description(format!("{company} can no longer be used for {uses}."))
                .confirm()
                .ok_text("Remove key")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| this.change_service(kind, true, window, cx));
                    true
                })
        });
    }

    /// Saves or removes a service off the UI thread: keys are in the Keychain.
    fn change_service(
        &mut self,
        kind: CloudKind,
        remove: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.voice.saving {
            return;
        }
        self.voice.saving = true;
        self.voice.error = None;
        let key = read_text(&self.voice.key, cx);
        let model = read_text(&self.voice.model, cx);
        let base_url = read_text(&self.voice.base_url, cx);
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    if remove {
                        engine.remove_speech_service(kind)
                    } else {
                        engine.set_speech_service(kind, &base_url, &model, &key)
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.voice.saving = false;
                let done = saved.is_ok();
                match saved {
                    Ok(()) => this.voice.editing = None,
                    Err(error) => this.voice.error = Some(error.to_string().into()),
                }
                this.voice_changed(cx);
                if done {
                    this.reader_key_saved(kind, remove, window, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn transcription_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let voice = &self.settings.voice;
        let devices = voice::devices(cx);
        let mut options: Vec<(SharedString, Option<Destination>)> = Vec::new();
        if voice.destination.is_none() {
            options.push(("Not set".into(), None));
        }
        options.push(("Off".into(), Some(Destination::Off)));
        let mac = cfg!(target_os = "macos") && devices.supported();
        let services = voice.services.iter().map(|s| Destination::Cloud(s.kind));
        options.extend(
            mac.then_some(Destination::Mac)
                .into_iter()
                .chain(services)
                .map(|d| (d.label().into(), Some(d))),
        );
        let note: SharedString = match voice.destination {
            _ if !devices.supported() => "Recording is not supported here.".into(),
            Some(Destination::Mac) => {
                "Where your speech is turned into text. Audio stays on this Mac.".into()
            }
            Some(Destination::Cloud(kind)) => format!(
                "Where your speech is turned into text. Each recording is sent to {} over https.",
                kind.label()
            )
            .into(),
            Some(Destination::Off) => "The microphone button and its shortcut are hidden.".into(),
            None => {
                "Where your speech is turned into text. Add a cloud service below to choose it."
                    .into()
            }
        };
        let destination = self.pick(
            "voice-destination",
            "Transcribe with",
            options,
            voice.destination,
            |this, value, _, cx| this.set(cx, |s| s.voice.destination = value),
            cx,
        );
        let shortcut = self.pick(
            "voice-shortcut",
            "Dictation shortcut",
            ShortcutMode::ALL
                .into_iter()
                .map(|mode| (mode.label().into(), mode))
                .collect(),
            voice.shortcut,
            |this, value, _, cx| this.set(cx, |s| s.voice.shortcut = value),
            cx,
        );
        let chosen = matches!(
            voice.destination,
            Some(Destination::Mac | Destination::Cloud(_))
        );
        let testing = self.voice.model_test.then_some(&self.voice.test);
        let label = match testing {
            Some(MicTest::Starting | MicTest::Recording { .. }) => "Stop",
            Some(MicTest::Transcribing) => "Transcribing…",
            _ => "Test model",
        };
        let test = Button::new("test-model")
            .outline()
            .small()
            .label(label)
            .disabled(!chosen || matches!(testing, Some(MicTest::Transcribing)))
            .on_click(cx.listener(|this, _, _, cx| {
                match (this.voice.model_test, &this.voice.test) {
                    (true, MicTest::Recording { .. }) => this.transcribe_test(cx),
                    (true, MicTest::Starting) => this.stop_microphone_test(cx),
                    _ => this.test_model(cx),
                }
            }));
        let mut rows = vec![
            setting_row(look, "Transcribe with", Some(note), destination),
            setting_row(
                look,
                "Test model",
                Some(
                    "Say a sentence. Cleanup is skipped, so you see exactly what the model heard."
                        .into(),
                ),
                test,
            ),
        ];
        rows.extend(self.voice.heard.clone().map(|heard| {
            div()
                .px_4()
                .py_2()
                .text_sm()
                .child(heard)
                .into_any_element()
        }));
        rows.extend([
            self.switch_row(
                look,
                "voice-raw-audio",
                "Raw audio",
                "Attach a recording instead of transcribing it when the model supports audio.",
                voice.raw_audio,
                |s, v| s.voice.raw_audio = v,
                cx,
            ),
            setting_row(
                look,
                "Dictation shortcut",
                Some(voice.shortcut.hint().into()),
                shortcut,
            ),
        ]);
        rows
    }

    fn service_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        for kind in CloudKind::ALL {
            let saved = self.settings.voice.service(kind);
            let note: SharedString = match saved {
                Some(service) if kind == CloudKind::Custom => {
                    format!("{} · {}", service.base_url, service.model).into()
                }
                Some(service) => format!("Added · {}", service.model).into(),
                None => "Not added.".into(),
            };
            let editing = self.voice.editing == Some(kind);
            let button = Button::new(("voice-service", kind as usize))
                .outline()
                .small()
                .label(match (editing, saved) {
                    (true, _) => "Cancel",
                    (false, Some(_)) => "Change",
                    (false, None) => "Add",
                })
                .accessibility_label(format!("{} dictation service", kind.label()))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.voice.editing == Some(kind) {
                        this.voice.editing = None;
                        cx.notify();
                    } else {
                        this.edit_service(kind, window, cx);
                    }
                }));
            rows.push(setting_row(look, kind.label(), Some(note), button));
            if editing {
                rows.push(self.service_form(look, kind, saved.is_some(), cx));
            }
        }
        rows
    }

    fn service_form(
        &self,
        look: &Look,
        kind: CloudKind,
        saved: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = &self.voice;
        let mut fields = v_flex().px_4().py_3().gap_2();
        if kind == CloudKind::Custom {
            fields = fields.child(labeled_field(look, "Base URL", &panel.base_url));
        }
        fields = fields
            .child(labeled_field(look, "Model", &panel.model))
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(look.muted).child(if saved {
                        "API key. Leave blank to keep the saved key."
                    } else {
                        "API key"
                    }))
                    .child(Input::new(&panel.key).aria_label("API key").px_3()),
            );
        if let Some(error) = &panel.error {
            fields = fields.child(div().text_xs().child(error.clone()));
        }
        let buttons =
            h_flex()
                .justify_end()
                .gap_2()
                .children(saved.then(|| {
                    Button::new("voice-service-remove")
                        .ghost()
                        .small()
                        .label("Remove key")
                        .icon(IconName::Trash)
                        .disabled(panel.saving)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.ask_remove_key(kind, window, cx)
                        }))
                }))
                .child(
                    Button::new("voice-service-save")
                        .primary()
                        .small()
                        .min_w(px(80.))
                        .label("Save")
                        .disabled(panel.saving)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.change_service(kind, false, window, cx)
                        })),
                );
        fields.child(buttons).into_any_element()
    }

    fn recognition_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let voice = &self.settings.voice;
        let language = self.pick(
            "voice-language",
            "Language",
            LANGUAGES
                .iter()
                .map(|&(code, name)| (name.into(), code.to_owned()))
                .collect(),
            voice.language.clone(),
            |this, value, _, cx| this.set(cx, |s| s.voice.language = value),
            cx,
        );
        let destination = voice.destination;
        let mac = destination == Some(Destination::Mac);
        let translate_note = match destination {
            Some(Destination::Cloud(kind)) if kind.translates() => {
                "Speak any language and get English text.".to_owned()
            }
            Some(Destination::Cloud(kind)) => format!("Not available with {}.", kind.label()),
            Some(Destination::Mac) => "Not available with Apple Speech.".to_owned(),
            _ => "Speak any language and get English text.".to_owned(),
        };
        let silence_note = if mac {
            "Apple Speech handles silence itself."
        } else if destination == Some(Destination::Cloud(CloudKind::OpenAi)) {
            "OpenAI handles silence itself."
        } else {
            "Skip silence and background noise before transcribing."
        };
        let filler_note = if mac {
            "Not available with Apple Speech."
        } else {
            "Drop “um” and “uh” from transcripts."
        };
        vec![
            setting_row(look, "Language", None, language),
            setting_row(
                look,
                "Translate to English",
                Some(translate_note.into()),
                self.toggle(
                    "voice-translate",
                    "Translate to English",
                    voice.translate,
                    |s, v| s.voice.translate = v,
                    cx,
                ),
            ),
            self.switch_row(
                look,
                "voice-silence",
                "Silence filtering",
                silence_note,
                voice.silence_filtering,
                |s, v| s.voice.silence_filtering = v,
                cx,
            ),
            self.switch_row(
                look,
                "voice-fillers",
                "Remove filler words",
                filler_note,
                voice.remove_fillers,
                |s, v| s.voice.remove_fillers = v,
                cx,
            ),
        ]
    }

    /// The entries of the personal dictionary, or of the current project's.
    fn words_locked(&self, project: bool) -> bool {
        let path = if project {
            "voice.project_words"
        } else {
            "voice.words"
        };
        self.locked_by(&[path]).is_some()
    }

    fn words(&self, project: bool) -> &[CustomWord] {
        let voice = &self.settings.voice;
        if !project {
            return &voice.words;
        }
        self.current_project
            .as_ref()
            .and_then(|id| voice.project_words.get(&id.0))
            .map_or(&[], Vec::as_slice)
    }

    fn set_words(&mut self, project: bool, words: Vec<CustomWord>, cx: &mut Context<Self>) {
        let id = self.current_project.as_ref().map(|id| id.0.clone());
        self.set(cx, |s| match (project, id) {
            (false, _) => s.voice.words = words,
            (true, Some(id)) if words.is_empty() => {
                s.voice.project_words.remove(&id);
            }
            (true, Some(id)) => {
                s.voice.project_words.insert(id, words);
            }
            (true, None) => {}
        });
    }

    fn add_word(&mut self, project: bool, window: &mut Window, cx: &mut Context<Self>) {
        let form = &self.voice.words[usize::from(project)];
        let clean = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let term = clean(&read_text(&form.term, cx));
        if term.is_empty() {
            return;
        }
        let aliases: Vec<String> = read_text(&form.aliases, cx)
            .split(',')
            .map(clean)
            .filter(|a| !a.is_empty())
            .collect();
        let mut words = self.words(project).to_vec();
        words.retain(|w| !w.term.eq_ignore_ascii_case(&term));
        let other = self.words(!project).len();
        if words.len() + other >= MAX_WORDS {
            self.notice =
                Some(format!("The dictionaries hold up to {MAX_WORDS} entries together.").into());
            return cx.notify();
        }
        words.push(CustomWord { term, aliases });
        for input in [form.term.clone(), form.aliases.clone()] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.set_words(project, words, cx);
    }

    fn dictionary(&self, look: &Look, project: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (title, note) = if project {
            (
                "Project dictionary",
                "Terms for the current project. They win over your own.",
            )
        } else {
            (
                "Your dictionary",
                "Names and terms to spell your way, saved on this device.",
            )
        };
        if project && self.current_project.is_none() {
            let note = "Open a project's chat to add terms for it.";
            return vec![setting_row(look, title, Some(note.into()), div())];
        }
        let words = self.words(project);
        let mut rows = vec![setting_row(look, title, Some(note.into()), div())];
        rows.extend(words.iter().enumerate().map(|(ix, word)| {
            let line = if word.aliases.is_empty() {
                word.term.clone()
            } else {
                format!("{} — heard as {}", word.term, word.aliases.join(", "))
            };
            h_flex()
                .px_4()
                .py_1()
                .gap_2()
                .child(div().flex_1().min_w_0().text_sm().child(line))
                .child(
                    Button::new((if project { "project-word" } else { "word" }, ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .accessibility_label(format!("Remove {}", word.term))
                        .disabled(self.words_locked(project))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let mut words = this.words(project).to_vec();
                            if ix < words.len() {
                                words.remove(ix);
                                this.set_words(project, words, cx);
                            }
                        })),
                )
                .into_any_element()
        }));
        let form = &self.voice.words[usize::from(project)];
        rows.push(
            h_flex()
                .px_4()
                .py_3()
                .gap_2()
                .child(
                    div().flex_1().child(
                        Input::new(&form.term)
                            .aria_label("Term")
                            .px_3()
                            .disabled(self.words_locked(project)),
                    ),
                )
                .child(
                    div().flex_1().child(
                        Input::new(&form.aliases)
                            .aria_label("Often heard as")
                            .disabled(self.words_locked(project))
                            .px_3(),
                    ),
                )
                .child(
                    Button::new(if project {
                        "add-project-word"
                    } else {
                        "add-word"
                    })
                    .outline()
                    .small()
                    .label("Add")
                    .disabled(self.words_locked(project))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.add_word(project, window, cx)),
                    ),
                )
                .into_any_element(),
        );
        rows
    }

    fn transcript_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut models = vec![("Use the text generation model".into(), None)];
        models.extend(
            self.text_models()
                .into_iter()
                .map(|(name, model)| (name, Some(model))),
        );
        let model = self.choice(
            "voice-cleanup-model",
            "Cleanup model",
            models,
            self.settings.voice.cleanup_model.clone(),
            |s, v| s.voice.cleanup_model = v,
            cx,
        );
        vec![
            self.switch_row(
                look,
                "voice-cleanup",
                "Clean up transcripts",
                "Off by default. Sends the transcript and nearby draft text, never audio, to the text generation model.",
                self.settings.voice.cleanup,
                |s, v| s.voice.cleanup = v,
                cx,
            ),
            setting_row(
                look,
                "Cleanup model",
                Some("Model for transcript cleanup, such as a cheaper or faster one.".into()),
                model,
            ),
            setting_row(
                look,
                "Cleanup instructions",
                Some("Leave blank for the built-in instructions.".into()),
                managed_note(
                    self.locked_by(&["voice.cleanup_instructions"]),
                    div().w(px(320.)).child(
                        Textarea::new(&self.voice.instructions)
                            .aria_label("Cleanup instructions")
                            .disabled(self.locked_by(&["voice.cleanup_instructions"]).is_some()),
                    ),
                ),
            ),
            setting_row(
                look,
                "Correction cue",
                Some("The phrase you say to fix a mistake, like “scratch that”.".into()),
                managed_note(
                    self.locked_by(&["voice.correction_cue"]),
                    div().w(px(220.)).child(
                        Input::new(&self.voice.cue)
                            .aria_label("Correction cue")
                            .px_3()
                            .disabled(self.locked_by(&["voice.correction_cue"]).is_some()),
                    ),
                ),
            ),
        ]
    }

    /// Reads which microphones are connected.
    pub(super) fn refresh_microphones(&mut self, cx: &mut Context<Self>) {
        let devices = voice::devices(cx);
        cx.spawn(async move |this, cx| {
            let connected = cx
                .background_spawn(async move { devices.microphones() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.voice.connected = connected;
                cx.notify();
            });
        })
        .detach();
    }

    /// The priority list as shown: the saved ones first, then the others.
    fn microphone_order(&self) -> Vec<Microphone> {
        let mut order = self.settings.voice.microphones.clone();
        let rest = self.voice.connected.iter();
        order.extend(
            rest.filter(|c| !self.settings.voice.microphones.iter().any(|m| m.id == c.id))
                .cloned(),
        );
        order
    }

    fn set_microphones(&mut self, order: Vec<Microphone>, cx: &mut Context<Self>) {
        self.set(cx, |s| s.voice.microphones = order);
    }

    fn stop_microphone_test(&mut self, cx: &mut Context<Self>) {
        self.voice.tests += 1;
        self.voice.test = MicTest::Idle;
        cx.notify();
    }

    fn test_microphone(&mut self, cx: &mut Context<Self>) {
        self.start_test(false, cx);
    }

    /// Records a sentence for "Transcribe with", without cleanup.
    fn test_model(&mut self, cx: &mut Context<Self>) {
        self.voice.heard = None;
        self.start_test(true, cx);
    }

    fn start_test(&mut self, model: bool, cx: &mut Context<Self>) {
        self.stop_microphone_test(cx);
        self.voice.model_test = model;
        self.voice.error = None;
        self.voice.denied = false;
        self.voice.test = MicTest::Starting;
        let test = self.voice.tests;
        let devices = voice::devices(cx);
        let priority = self.settings.voice.microphones.clone();
        let speech = model && self.settings.voice.destination == Some(Destination::Mac);
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move {
                    match devices.microphone_access() {
                        Access::Granted => {
                            if speech && devices.speech_access() != Access::Granted {
                                return Err("Speech recognition access is off.".to_owned());
                            }
                            let connected = devices.microphones();
                            devices.open(pick_microphone(&priority, &connected))
                        }
                        Access::Denied => Err(MICROPHONE_OFF.to_owned()),
                        Access::Unavailable(why) => Err(why),
                    }
                })
                .await;
            let started = this.update(cx, |this, cx| {
                let since = cx.background_executor().now();
                if this.voice.tests != test {
                    return false;
                }
                cx.notify();
                match opened {
                    Ok(capture) => {
                        this.voice.test = MicTest::Recording {
                            capture,
                            samples: Vec::new(),
                            since,
                        };
                        true
                    }
                    Err(error) => {
                        this.voice.test = MicTest::Idle;
                        if model {
                            this.voice.heard = Some(error.into());
                        } else {
                            this.voice.denied = error == MICROPHONE_OFF;
                            this.voice.error = Some(error.into());
                        }
                        false
                    }
                }
            });
            if !matches!(started, Ok(true)) {
                return;
            }
            let mut drawn = None;
            loop {
                cx.background_executor().timer(TICK).await;
                let more = this.update(cx, |this, cx| this.tick_microphone_test(test, drawn, cx));
                match more {
                    Ok(Some(seen)) => drawn = Some(seen),
                    _ => return,
                }
            }
        })
        .detach();
    }

    /// Moves the test on; `None` once it ended, else the draws seen so far.
    fn tick_microphone_test(
        &mut self,
        test: u64,
        drawn: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if self.voice.tests != test {
            return None;
        }
        // Leaving the page releases the microphone and stops the playback.
        let seen = self.voice.drawn.get();
        if drawn == Some(seen) {
            self.stop_microphone_test(cx);
            return None;
        }
        cx.notify();
        let now = cx.background_executor().now();
        match &mut self.voice.test {
            MicTest::Recording {
                capture,
                samples,
                since,
            } => {
                if let Err(error) = capture.read(samples) {
                    self.stop_microphone_test(cx);
                    if self.voice.model_test {
                        self.voice.heard = Some(error.into());
                    } else {
                        self.voice.error = Some(error.into());
                    }
                    return None;
                }
                if samples.len() >= TEST_SAMPLES || now - *since >= TEST_TIME {
                    self.end_recording(cx);
                }
            }
            MicTest::Playing(sound) => {
                if sound.word().is_none() {
                    self.stop_microphone_test(cx);
                    return None;
                }
            }
            MicTest::Idle | MicTest::Starting | MicTest::Transcribing => return None,
        }
        Some(seen)
    }

    fn end_recording(&mut self, cx: &mut Context<Self>) {
        if self.voice.model_test {
            self.transcribe_test(cx);
        } else {
            self.play_microphone_test(cx);
        }
    }

    /// Releases the microphone and shows the words the model heard.
    fn transcribe_test(&mut self, cx: &mut Context<Self>) {
        let MicTest::Recording { samples, .. } = std::mem::take(&mut self.voice.test) else {
            return;
        };
        self.voice.test = MicTest::Transcribing;
        let test = self.voice.tests;
        let (engine, host) = (self.engine.clone(), voice::devices(cx));
        let project = self.current_project.clone();
        cx.spawn(async move |this, cx| {
            let heard = cx
                .background_spawn(async move {
                    let project = project.as_ref().map(|p| p.0.as_str());
                    engine.transcribe(host.as_ref(), &samples, project)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.voice.tests != test {
                    return;
                }
                this.voice.test = MicTest::Idle;
                this.voice.heard = Some(match heard {
                    Ok((text, _)) if text.is_empty() => "No speech recognized. Try again.".into(),
                    Ok((text, _)) => text.into(),
                    Err(error) => error.to_string().into(),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Releases the microphone and plays what it heard.
    fn play_microphone_test(&mut self, cx: &mut Context<Self>) {
        let MicTest::Recording { samples, .. } = std::mem::take(&mut self.voice.test) else {
            return;
        };
        if samples.is_empty() {
            self.voice.error = Some("That microphone delivered no sound.".into());
            return cx.notify();
        }
        let heard = wav(&samples[..samples.len().min(TEST_SAMPLES)]);
        match voice::devices(cx).play(&heard) {
            Ok(sound) => self.voice.test = MicTest::Playing(sound),
            Err(error) => self.voice.error = Some(error.into()),
        }
        cx.notify();
    }

    fn microphone_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        self.voice.drawn.set(self.voice.drawn.get() + 1);
        let refresh = Button::new("refresh-microphones")
            .outline()
            .small()
            .label("Refresh microphones")
            .on_click(cx.listener(|this, _, _, cx| this.refresh_microphones(cx)));
        let mut rows = vec![setting_row(
            look,
            "Microphone",
            Some("Voice input uses the first connected microphone in this list.".into()),
            refresh,
        )];
        let order = self.microphone_order();
        let connected = |id: &str| self.voice.connected.iter().any(|c| c.id == id);
        rows.extend(order.iter().enumerate().map(|(ix, microphone)| {
            let present = connected(&microphone.id);
            let line = if present {
                microphone.label.clone()
            } else {
                format!("{} — not connected", microphone.label)
            };
            let up = (ix > 0).then(|| {
                Button::new(("microphone-up", ix))
                    .ghost()
                    .xsmall()
                    .icon(IconName::ChevronUp)
                    .accessibility_label(format!("Move {} up", microphone.label))
                    .disabled(self.locked_by(&["voice.microphones"]).is_some())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mut order = this.microphone_order();
                        if ix < order.len() {
                            order.swap(ix - 1, ix);
                            this.set_microphones(order, cx);
                        }
                    }))
            });
            let forget = (!present).then(|| {
                Button::new(("microphone-forget", ix))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .accessibility_label(format!("Remove {}", microphone.label))
                    .disabled(self.locked_by(&["voice.microphones"]).is_some())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mut order = this.settings.voice.microphones.clone();
                        if ix < order.len() {
                            order.remove(ix);
                            this.set_microphones(order, cx);
                        }
                    }))
            });
            h_flex()
                .px_4()
                .py_1()
                .gap_2()
                .child(div().flex_1().min_w_0().text_sm().child(line))
                .children(up)
                .children(forget)
                .into_any_element()
        }));
        let test = match self.voice.model_test {
            true => &MicTest::Idle,
            false => &self.voice.test,
        };
        let (label, note): (&str, &str) = match test {
            MicTest::Idle | MicTest::Transcribing => (
                "Test microphone",
                "Records ten seconds, then plays them back. Nothing is saved or sent.",
            ),
            MicTest::Starting => ("Stop", "Starting the microphone…"),
            MicTest::Recording { .. } => ("Stop and play", "Recording. Say something."),
            MicTest::Playing(_) => ("Stop", "Playing what was heard."),
        };
        let test = Button::new("test-microphone")
            .outline()
            .small()
            .label(label)
            .on_click(cx.listener(|this, _, _, cx| match this.voice.test {
                _ if this.voice.model_test => this.test_microphone(cx),
                MicTest::Idle | MicTest::Transcribing => this.test_microphone(cx),
                MicTest::Recording { .. } => this.play_microphone_test(cx),
                MicTest::Starting | MicTest::Playing(_) => this.stop_microphone_test(cx),
            }));
        rows.push(setting_row(
            look,
            "Test microphone",
            Some(note.into()),
            test,
        ));
        if let Some(error) = self
            .voice
            .error
            .as_ref()
            .filter(|_| self.voice.editing.is_none())
        {
            rows.push(
                div()
                    .px_4()
                    .py_2()
                    .text_xs()
                    .child(error.clone())
                    .when(self.voice.denied, |row| {
                        row.child(
                            Button::new("test-system-settings")
                                .outline()
                                .small()
                                .label("Open System Settings")
                                .on_click(|_, _, cx| cx.open_url(voice::MICROPHONE_SETTINGS)),
                        )
                    })
                    .into_any_element(),
            );
        }
        rows
    }

    pub(super) fn voice_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let transcription = self.transcription_rows(&look, cx);
        let services = self.service_rows(&look, cx);
        let recognition = self.recognition_rows(&look, cx);
        let mut dictionary = self.dictionary(&look, false, cx);
        dictionary.extend(self.dictionary(&look, true, cx));
        let transcripts = self.transcript_rows(&look, cx);
        let microphones = self.microphone_rows(&look, cx);
        let read_aloud = self.read_aloud_rows(&look, cx);
        vec![
            self.section(&look, Group::Transcription, transcription),
            self.section(&look, Group::SpeechServices, services),
            self.section(&look, Group::Recognition, recognition),
            self.section(&look, Group::Dictionary, dictionary),
            self.section(&look, Group::TranscriptCleanup, transcripts),
            self.section(&look, Group::Microphone, microphones),
            self.section(&look, Group::ReadAloud, read_aloud),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};
    use perihelion_engine::Engine;
    use std::sync::Arc;

    #[gpui_kit::test]
    fn choosing_where_audio_goes_and_adding_terms_saves_them(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        engine
            .set_speech_service(CloudKind::OpenAi, "", "", "sk-test")
            .unwrap();
        let fake = crate::voice::fake::Fake::default();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::voice::install(Arc::new(fake.clone()), app);
        });
        let (view, cx) =
            cx.add_window_view(|window, cx| SettingsView::new(engine.clone(), None, window, cx));
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.show_voice(window, cx);
                view.set(cx, |s| {
                    s.voice.destination = Some(Destination::Cloud(CloudKind::OpenAi));
                });
                view.voice.words[0]
                    .term
                    .update(cx, |input, cx| input.set_value("  Perihelion ", window, cx));
                view.voice.words[0]
                    .aliases
                    .update(cx, |input, cx| input.set_value("peri helion, ", window, cx));
                view.add_word(false, window, cx);
                // Without a current project there is nowhere to add to.
                view.voice.words[1]
                    .term
                    .update(cx, |input, cx| input.set_value("x", window, cx));
                view.add_word(true, window, cx);
            });
            window.render_frame(app);
        });
        let voice = engine.settings().unwrap().voice;
        assert_eq!(
            voice.destination,
            Some(Destination::Cloud(CloudKind::OpenAi))
        );
        assert_eq!(voice.words.len(), 1);
        assert_eq!(voice.words[0].term, "Perihelion");
        assert_eq!(voice.words[0].aliases, ["peri helion"]);
        assert!(voice.project_words.is_empty());
        assert_eq!(voice.services.len(), 1, "saving kept the engine's service");
    }

    #[gpui_kit::test]
    fn the_microphone_test_plays_back_and_releases_the_device(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        engine
            .update_settings(|s| {
                s.voice.microphones = vec![Microphone {
                    id: "usb".into(),
                    label: "USB".into(),
                }];
            })
            .unwrap();
        let fake = crate::voice::fake::Fake::default();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::voice::install(Arc::new(fake.clone()), app);
        });
        let (view, cx) =
            cx.add_window_view(|window, cx| SettingsView::new(engine.clone(), None, window, cx));
        cx.update(|window, app| {
            view.update(app, |view, cx| view.show_voice(window, cx));
        });
        cx.run_until_parked();
        let state = || {
            let state = fake.0.lock().unwrap();
            (state.open, state.speaking, state.opened.clone())
        };
        cx.update(|_, app| view.update(app, |view, cx| view.test_microphone(cx)));
        cx.run_until_parked();
        assert_eq!(state(), (1, 0, vec![Some("usb".to_owned())]));
        cx.executor().advance_clock(TICK * 3);
        cx.run_until_parked();
        assert_eq!(state().0, 1, "shown, so still recording");
        cx.update(|_, app| view.update(app, |view, cx| view.play_microphone_test(cx)));
        cx.run_until_parked();
        assert_eq!((state().0, state().1), (0, 1));

        cx.update(|_, app| view.update(app, |view, cx| view.test_microphone(cx)));
        cx.run_until_parked();
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::General, window, cx)
            });
        });
        for _ in 0..3 {
            cx.executor().advance_clock(TICK);
            cx.run_until_parked();
        }
        assert_eq!(
            (state().0, state().1),
            (0, 0),
            "leaving the page released it"
        );
    }

    #[gpui_kit::test]
    fn test_model_shows_the_words_heard_without_cleanup(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        engine
            .update_settings(|s| {
                s.voice.destination = Some(Destination::Mac);
                s.voice.cleanup = true;
            })
            .unwrap();
        let fake = crate::voice::fake::Fake::default();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::voice::install(Arc::new(fake.clone()), app);
        });
        let (view, cx) =
            cx.add_window_view(|window, cx| SettingsView::new(engine.clone(), None, window, cx));
        cx.update(|window, app| {
            view.update(app, |view, cx| view.show_voice(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, app| {
            window.render_frame(app);
            window.click("test-model", app);
        });
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().open, 1);
        cx.executor().advance_clock(TICK * 3);
        cx.run_until_parked();
        cx.update(|window, app| {
            window.render_frame(app);
            window.click("test-model", app);
        });
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().open, 0, "released");
        cx.update(|_, app| {
            let heard = view.read(app).voice.heard.clone();
            assert_eq!(heard.as_deref(), Some("ship the fix"));
        });
    }

    #[gpui_kit::test]
    fn a_silent_or_refused_microphone_ends_the_test_and_says_so(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let fake = crate::voice::fake::Fake::default();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::voice::install(Arc::new(fake.clone()), app);
        });
        let (view, cx) =
            cx.add_window_view(|window, cx| SettingsView::new(engine.clone(), None, window, cx));
        cx.update(|window, app| {
            view.update(app, |view, cx| view.show_voice(window, cx));
        });
        cx.run_until_parked();

        fake.0.lock().unwrap().silent = true;
        cx.update(|_, app| view.update(app, |view, cx| view.test_microphone(cx)));
        cx.run_until_parked();
        for _ in 0..3 {
            cx.executor().advance_clock(TEST_TIME / 2);
            cx.run_until_parked();
        }
        assert_eq!(fake.0.lock().unwrap().open, 0, "ended by the clock");
        cx.update(|_, app| {
            let voice = &view.read(app).voice;
            assert!(voice.error.as_ref().is_some_and(|e| e.contains("no sound")));
        });

        fake.0.lock().unwrap().deny_microphone = true;
        cx.update(|_, app| view.update(app, |view, cx| view.test_microphone(cx)));
        cx.run_until_parked();
        cx.update(|window, app| {
            window.render_frame(app);
            assert!(window.try_find("test-system-settings").is_some());
        });
    }
}
