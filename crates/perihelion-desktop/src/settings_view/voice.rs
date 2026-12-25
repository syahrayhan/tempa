//! Settings → Voice: where dictated audio is turned into text, and how.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, Subscription, Window, div, px,
};
use perihelion_engine::{CloudKind, CustomWord, Destination, MAX_WORDS, ShortcutMode};

use super::pages::SettingsTab;
use super::{
    Group, Look, Sections, SettingsEvent, SettingsView, labeled_field, read_text, setting_row,
};
use crate::motion::Button;
use crate::voice;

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
        }
    }

    /// Whether a form holds something not saved.
    pub(super) fn unfinished(&self, cx: &gpui_kit::App) -> bool {
        self.saving || (self.editing.is_some() && !read_text(&self.key, cx).is_empty())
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

    /// Saves or removes a service off the UI thread: keys are in the Keychain.
    fn change_service(&mut self, kind: CloudKind, remove: bool, cx: &mut Context<Self>) {
        if self.voice.saving {
            return;
        }
        self.voice.saving = true;
        self.voice.error = None;
        let key = read_text(&self.voice.key, cx);
        let model = read_text(&self.voice.model, cx);
        let base_url = read_text(&self.voice.base_url, cx);
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    if remove {
                        engine.remove_speech_service(kind)
                    } else {
                        engine.set_speech_service(kind, &base_url, &model, &key)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.voice.saving = false;
                match saved {
                    Ok(()) => this.voice.editing = None,
                    Err(error) => this.voice.error = Some(error.to_string().into()),
                }
                this.voice_changed(cx);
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
        vec![
            setting_row(look, "Transcribe with", Some(note), destination),
            setting_row(
                look,
                "Dictation shortcut",
                Some(voice.shortcut.hint().into()),
                shortcut,
            ),
        ]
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
        let buttons = h_flex()
            .justify_end()
            .gap_2()
            .children(saved.then(|| {
                Button::new("voice-service-remove")
                    .ghost()
                    .small()
                    .label("Remove key")
                    .icon(IconName::Trash)
                    .disabled(panel.saving)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.change_service(kind, true, cx)),
                    )
            }))
            .child(
                Button::new("voice-service-save")
                    .primary()
                    .small()
                    .min_w(px(80.))
                    .label("Save")
                    .disabled(panel.saving)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.change_service(kind, false, cx)),
                    ),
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
                    div()
                        .flex_1()
                        .child(Input::new(&form.term).aria_label("Term").px_3()),
                )
                .child(
                    div().flex_1().child(
                        Input::new(&form.aliases)
                            .aria_label("Often heard as")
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
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.add_word(project, window, cx)),
                    ),
                )
                .into_any_element(),
        );
        rows
    }

    fn transcript_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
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
                "Cleanup instructions",
                Some("Leave blank for the built-in instructions.".into()),
                div().w(px(320.)).child(
                    Textarea::new(&self.voice.instructions).aria_label("Cleanup instructions"),
                ),
            ),
            setting_row(
                look,
                "Correction cue",
                Some("The phrase you say to fix a mistake, like “scratch that”.".into()),
                div()
                    .w(px(220.))
                    .child(Input::new(&self.voice.cue).aria_label("Correction cue").px_3()),
            ),
        ]
    }

    pub(super) fn voice_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let transcription = self.transcription_rows(&look, cx);
        let services = self.service_rows(&look, cx);
        let recognition = self.recognition_rows(&look, cx);
        let mut dictionary = self.dictionary(&look, false, cx);
        dictionary.extend(self.dictionary(&look, true, cx));
        let transcripts = self.transcript_rows(&look, cx);
        vec![
            self.section(&look, Group::Transcription, transcription),
            self.section(&look, Group::SpeechServices, services),
            self.section(&look, Group::Recognition, recognition),
            self.section(&look, Group::Dictionary, dictionary),
            self.section(&look, Group::TranscriptCleanup, transcripts),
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
}
