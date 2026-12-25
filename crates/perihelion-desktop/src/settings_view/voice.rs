//! Settings → Voice: where dictated audio is turned into text, and how.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, Window, div, px,
};
use perihelion_engine::{CloudKind, Destination, ShortcutMode};

use super::pages::SettingsTab;
use super::{
    Group, Look, Sections, SettingsEvent, SettingsView, labeled_field, read_text, setting_row,
};
use crate::motion::Button;
use crate::voice;

/// What the page's forms hold.
pub(super) struct VoicePanel {
    /// The service whose form is open.
    editing: Option<CloudKind>,
    key: Entity<InputState>,
    model: Entity<InputState>,
    base_url: Entity<InputState>,
    saving: bool,
    error: Option<SharedString>,
}

impl VoicePanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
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

    pub(super) fn voice_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let transcription = self.transcription_rows(&look, cx);
        let services = self.service_rows(&look, cx);
        vec![
            self.section(&look, Group::Transcription, transcription),
            self.section(&look, Group::SpeechServices, services),
        ]
    }
}
