//! Settings → Voice → Read aloud: who reads replies, with which model and voice, and a
//! sample of it. A cloud service is confirmed in its key form before it is used.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::StyledExt as _;
use perihelion_engine::{
    READ_CLOUDS, SpeechCatalog, SpeechModel, SpeechRequest, read_company, read_label,
};

use super::*;

const SAMPLE: &str = "This is Perihelion. Your agent’s response is ready to read aloud.";

/// What the Read aloud card holds besides the settings.
pub(super) struct ReadPanel {
    /// The service whose key form is open.
    pub(super) asking: Option<CloudKind>,
    /// What the chosen service lists, or why it lists nothing; none while it is asked.
    catalog: Option<(CloudKind, Result<SpeechCatalog, String>)>,
    /// Counts catalog requests, so a late answer is dropped.
    loads: u64,
    /// A voice typed by hand, for a model that lists none.
    voice: Entity<InputState>,
    preview: Option<Preview>,
    /// Counts previews.
    previews: u64,
    /// Why the last preview didn't play.
    error: Option<SharedString>,
    _typed: Subscription,
}

/// A sample being made or played.
struct Preview {
    sound: Option<Box<dyn Sound>>,
    /// Stops the requests under way.
    stop: Arc<AtomicBool>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl ReadPanel {
    pub(super) fn new(
        settings: &perihelion_engine::AppSettings,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Self {
        let voice = cx.new(|cx| InputState::new(window, cx).placeholder("Default voice"));
        voice.update(cx, |input, cx| {
            input.set_value(settings.voice.read_voice.clone(), window, cx)
        });
        let typed = cx.subscribe(&voice, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = read_text(&input, cx);
                this.voice.read.preview = None;
                this.set(cx, |s| s.voice.read_voice = value);
            }
        });
        Self {
            asking: None,
            catalog: None,
            loads: 0,
            voice,
            preview: None,
            previews: 0,
            error: None,
            _typed: typed,
        }
    }
}

impl SettingsView {
    /// Asks the chosen service for its models and voices.
    pub(crate) fn load_speech_catalog(&mut self, cx: &mut Context<Self>) {
        let Some(kind) = self.engine.read_cloud(&self.settings.voice) else {
            return;
        };
        self.voice.read.loads += 1;
        self.voice.read.catalog = None;
        let load = self.voice.read.loads;
        let (engine, devices) = (self.engine.clone(), voice::devices(cx));
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_spawn(async move {
                    let send = |request: &SpeechRequest| devices.send_speech(&engine, request);
                    engine.speech_catalog(kind, &send)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.voice.read.loads == load {
                    this.voice.read.catalog = Some((kind, got));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// `None` for off, `Some(None)` for the system voice.
    fn pick_reader(
        &mut self,
        choice: Option<Option<CloudKind>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match choice {
            // A cloud service is confirmed first.
            Some(Some(kind)) => self.ask_for_reader(kind, window, cx),
            _ => self.use_reader(choice, window, cx),
        }
    }

    fn ask_for_reader(&mut self, kind: CloudKind, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_service(kind, window, cx);
        self.voice.editing = None;
        self.voice.read.asking = Some(kind);
    }

    /// Switches to it, with its own default model and voice.
    fn use_reader(
        &mut self,
        choice: Option<Option<CloudKind>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        (self.voice.read.voice).update(cx, |input, cx| input.set_value("", window, cx));
        let read = &mut self.voice.read;
        (read.asking, read.preview, read.error) = (None, None, None);
        self.set(cx, |s| {
            s.voice.read_aloud = choice.is_some();
            s.voice.read_cloud = choice.flatten();
            s.voice.read_model.clear();
            s.voice.read_voice.clear();
        });
        self.load_speech_catalog(cx);
        cx.notify();
    }

    /// The key form's service was saved or removed.
    pub(super) fn reader_key_saved(
        &mut self,
        kind: CloudKind,
        removed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.voice.read.asking != Some(kind) {
            return;
        }
        self.voice.read.asking = None;
        if removed {
            self.voice.read.preview = None;
        } else if self.engine.read_cloud(&self.settings.voice) == Some(kind) {
            self.load_speech_catalog(cx);
        } else {
            self.use_reader(Some(Some(kind)), window, cx);
        }
    }

    fn reader_form(&self, look: &Look, kind: CloudKind, cx: &mut Context<Self>) -> AnyElement {
        let panel = &self.voice;
        let (name, company) = (read_label(kind), read_company(kind));
        let saved = self.settings.voice.service(kind).is_some();
        let active = self.engine.read_cloud(&self.settings.voice) == Some(kind);
        // A saved key that read aloud doesn't use yet is only confirmed.
        let typed = active || !saved;
        let title = if active {
            format!("Manage {company} key")
        } else {
            format!("Read replies aloud with {name}?")
        };
        let mut form = v_flex()
            .px_4()
            .py_3()
            .gap_2()
            .child(div().text_sm().font_medium().child(title))
            .child(div().text_xs().text_color(look.muted).child(format!(
                "Replies you play are sent to {company}, which bills its API key. The key is \
                 shared with dictation."
            )));
        if typed {
            form = form
                .child(Input::new(&panel.key).aria_label("API key").px_3())
                .when(active, |form| {
                    let note = "Updating the key keeps read aloud on.";
                    form.child(div().text_xs().text_color(look.muted).child(note))
                });
        }
        if let Some(error) = &panel.error {
            form = form.child(div().text_xs().child(error.clone()));
        }
        let buttons =
            h_flex()
                .justify_end()
                .gap_2()
                .children(active.then(|| {
                    Button::new("read-key-remove")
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
                    Button::new("read-key-cancel")
                        .outline()
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.voice.read.asking = None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("read-key-save")
                        .primary()
                        .small()
                        .label(match (typed, active) {
                            (false, _) => format!("Use {name}"),
                            (true, true) => "Save key".to_owned(),
                            (true, false) => "Save and enable".to_owned(),
                        })
                        .disabled(panel.saving)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if typed {
                                this.change_service(kind, false, window, cx);
                            } else {
                                this.use_reader(Some(Some(kind)), window, cx);
                            }
                        })),
                );
        form.child(buttons).into_any_element()
    }

    /// The model and voice rows of a cloud service.
    fn voice_rows(&self, look: &Look, kind: CloudKind, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some((listed, Ok(catalog))) = &self.voice.read.catalog else {
            return Vec::new();
        };
        if *listed != kind || catalog.models.is_empty() {
            return Vec::new();
        }
        let voice = &self.settings.voice;
        let chosen = match voice.read_model.as_str() {
            "" => catalog.default_model.clone(),
            model => model.to_owned(),
        };
        let name = |model: &SpeechModel| (model.name.clone().into(), model.id.clone());
        let model = self.pick(
            "voice-read-model",
            "Read-aloud model",
            catalog.models.iter().map(name).collect(),
            chosen.clone(),
            |this, value: String, window, cx| {
                this.voice.read.preview = None;
                (this.voice.read.voice).update(cx, |input, cx| input.set_value("", window, cx));
                this.set(cx, |s| {
                    s.voice.read_model = value;
                    s.voice.read_voice.clear();
                });
            },
            cx,
        );
        let voices = (catalog.models.iter())
            .find(|m| m.id == chosen)
            .map_or(&[][..], |m| &m.voices[..]);
        let control = if voices.is_empty() {
            div()
                .w(px(220.))
                .child(
                    Input::new(&self.voice.read.voice)
                        .aria_label("Read-aloud voice")
                        .px_3()
                        .disabled(self.locked_by(&["voice.read_voice"]).is_some()),
                )
                .into_any_element()
        } else {
            let options = std::iter::once(("Default".into(), String::new()))
                .chain(
                    voices
                        .iter()
                        .map(|(id, name)| (name.clone().into(), id.clone())),
                )
                .collect();
            self.pick(
                "voice-read-voice",
                "Read-aloud voice",
                options,
                voice.read_voice.clone(),
                |this, value: String, _, cx| {
                    this.voice.read.preview = None;
                    this.set(cx, |s| s.voice.read_voice = value);
                },
                cx,
            )
        };
        let company = read_company(kind);
        vec![
            setting_row(
                look,
                "Model",
                Some(format!("The {company} model that reads replies aloud.").into()),
                model,
            ),
            setting_row(
                look,
                "Voice",
                Some("An empty value uses the provider’s default voice.".into()),
                control,
            ),
        ]
    }

    /// Stops the sample as the app quits; true if its request is under way.
    pub(crate) fn end_preview(&mut self) -> bool {
        (self.voice.read.preview.take()).is_some_and(|preview| preview.sound.is_none())
    }

    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        self.voice.read.error = None;
        if self.voice.read.preview.take().is_some() {
            return cx.notify();
        }
        self.voice.read.previews += 1;
        let run = self.voice.read.previews;
        let stop = Arc::new(AtomicBool::new(false));
        let mut preview = Preview {
            sound: None,
            stop: stop.clone(),
        };
        let settings = self.settings.voice.clone();
        let devices = voice::devices(cx);
        let kind = self.engine.read_cloud(&settings);
        if kind.is_none() {
            let speed = f32::from(settings.read_speed) / 100.;
            match devices.speak(SAMPLE, speed, &settings.language) {
                Ok(sound) => preview.sound = Some(sound),
                Err(error) => {
                    self.voice.read.error = Some(error.into());
                    return cx.notify();
                }
            }
        }
        self.voice.read.preview = Some(preview);
        if let Some(kind) = kind {
            let engine = self.engine.clone();
            let speed = settings.read_speed;
            cx.spawn(async move |this, cx| {
                let got = cx
                    .background_spawn(async move {
                        perihelion_git::cancellable(stop, || {
                            let send =
                                |request: &SpeechRequest| devices.send_speech(&engine, request);
                            let voice = engine.speech_voice(kind, &settings, &send)?;
                            engine.speech(&voice, speed, SAMPLE, &send)
                        })
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let devices = voice::devices(cx);
                    let read = &mut this.voice.read;
                    let Some(preview) = read.preview.as_mut().filter(|_| read.previews == run)
                    else {
                        return;
                    };
                    match got.and_then(|speech| {
                        let sound = devices.play(&speech.audio)?;
                        sound.set_rate(f32::from(speed) / f32::from(speech.speed.max(1)));
                        Ok(sound)
                    }) {
                        Ok(sound) => preview.sound = Some(sound),
                        Err(error) => {
                            read.preview = None;
                            read.error = Some(error.into());
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        // Leaving the page stops it, as for the microphone test.
        cx.spawn(async move |this, cx| {
            let mut drawn = None;
            loop {
                cx.background_executor().timer(TICK).await;
                let more = this.update(cx, |this, cx| {
                    let seen = this.voice.drawn.get();
                    let read = &mut this.voice.read;
                    let preview = read.preview.as_ref().filter(|_| read.previews == run)?;
                    let over = preview.sound.as_ref().is_some_and(|s| s.word().is_none());
                    if over || drawn == Some(seen) {
                        read.preview = None;
                    }
                    cx.notify();
                    read.preview.is_some().then_some(seen)
                });
                match more {
                    Ok(Some(seen)) => drawn = Some(seen),
                    _ => return,
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Under "Speech provider": where a reply goes and who pays, and why a service lists
    /// nothing.
    fn reader_note(&self, cloud: Option<CloudKind>, supported: bool) -> SharedString {
        match cloud {
            _ if !supported => "Speech is not supported here.".into(),
            Some(kind) if self.settings.voice.service(kind).is_none() => format!(
                "There is no {} API key. Add one with the key button.",
                read_company(kind)
            )
            .into(),
            Some(kind) => {
                let mut note = format!(
                    "Reads a finished reply with the button beside it. The reply's text is sent \
                     to {} over https, which bills your API key.",
                    read_company(kind)
                );
                if let Some((listed, Err(error))) = &self.voice.read.catalog
                    && *listed == kind
                {
                    note = format!("{note} {error}");
                }
                note.into()
            }
            None => "Reads a finished reply on this device with the button beside it.".into(),
        }
    }

    pub(super) fn read_aloud_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let voice = &self.settings.voice;
        let supported = voice::devices(cx).supported();
        let cloud = self.engine.read_cloud(voice).filter(|_| supported);
        let mut options = vec![("Off".into(), None), ("System voice".into(), Some(None))];
        if supported {
            let services = READ_CLOUDS.map(|kind| (read_label(kind).into(), Some(Some(kind))));
            options.extend(services);
        }
        let provider = self.pick(
            "voice-read-aloud",
            "Speech provider",
            options,
            voice.read_aloud.then_some(cloud),
            |this, value, window, cx| this.pick_reader(value, window, cx),
            cx,
        );
        let provider = h_flex()
            .gap_1()
            .items_center()
            .child(provider)
            .children(cloud.map(|kind| {
                Button::new("read-aloud-key")
                    .ghost()
                    .small()
                    .icon(IconName::KeyRound)
                    .accessibility_label("Manage read-aloud key")
                    .tooltip("Manage key")
                    .disabled(self.read_only("Speech provider"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.ask_for_reader(kind, window, cx);
                        cx.notify();
                    }))
            }));
        let note = self.reader_note(cloud, supported);
        let mut rows = vec![setting_row(look, "Speech provider", Some(note), provider)];
        if let Some(kind) = self.voice.read.asking {
            rows.push(self.reader_form(look, kind, cx));
        }
        if let Some(kind) = cloud {
            rows.extend(self.voice_rows(look, kind, cx));
        }
        let speed = self.pick(
            "voice-read-speed",
            "Reading speed",
            [75u16, 100, 125, 150]
                .into_iter()
                .map(|s| (format!("{}×", f32::from(s) / 100.).into(), s))
                .collect(),
            voice.read_speed,
            |this, value, _, cx| {
                this.voice.read.preview = None;
                this.set(cx, |s| s.voice.read_speed = value);
            },
            cx,
        );
        rows.push(setting_row(look, "Reading speed", None, speed));
        rows.push(self.switch_row(
            look,
            "voice-read-code",
            "Read code blocks",
            "Code blocks are skipped by default.",
            voice.read_code,
            |s, v| s.voice.read_code = v,
            cx,
        ));
        if voice.read_aloud && supported {
            let playing = self.voice.read.preview.is_some();
            let button = Button::new("read-aloud-preview")
                .outline()
                .small()
                .label(if playing {
                    "Stop preview"
                } else {
                    "Play preview"
                })
                .on_click(cx.listener(|this, _, _, cx| this.toggle_preview(cx)));
            let note = self.voice.read.error.clone().unwrap_or_else(|| {
                "Play a short sample using the selected speech provider.".into()
            });
            rows.push(setting_row(look, "Preview", Some(note), button));
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};
    use perihelion_engine::Engine;

    #[gpui_kit::test]
    fn a_cloud_voice_is_confirmed_listed_and_previewed(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let fake = crate::voice::fake::Fake::default();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::voice::install(Arc::new(fake.clone()), app);
        });
        let (view, cx) =
            cx.add_window_view(|window, cx| SettingsView::new(engine.clone(), None, window, cx));
        let kind = CloudKind::ElevenLabs;
        cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.show_voice(window, cx);
                view.pick_reader(Some(Some(kind)), window, cx);
                assert!(
                    !view.settings.voice.read_aloud,
                    "not before it is confirmed"
                );
                view.voice
                    .key
                    .update(cx, |input, cx| input.set_value("sk-test", window, cx));
                view.change_service(kind, false, window, cx);
            });
        });
        cx.run_until_parked();
        let voice = engine.settings().unwrap().voice;
        assert_eq!(engine.read_cloud(&voice), Some(kind));
        assert_eq!(voice.destination, None, "dictation was not chosen for it");
        let asked = || fake.0.lock().unwrap().sent.clone();
        assert!(asked()[0].0.ends_with("/v1/models"), "{:?}", asked());
        cx.update(|window, app| {
            view.update(app, |view, cx| view.toggle_preview(cx));
            window.render_frame(app);
        });
        cx.run_until_parked();
        let (url, body) = asked().pop().unwrap();
        assert!(url.contains("/text-to-speech/"), "{url}");
        assert!(body.contains("This is Perihelion"), "{body}");
        assert_eq!(fake.0.lock().unwrap().played, [b"mp3".to_vec()]);
        cx.update(|_, app| view.update(app, |view, cx| view.toggle_preview(cx)));
        assert_eq!(fake.0.lock().unwrap().speaking, 0, "stopped");
        // A refused key is said where the preview is.
        fake.0.lock().unwrap().status = 401;
        cx.update(|_, app| view.update(app, |view, cx| view.toggle_preview(cx)));
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |view, _| view.voice.read.error.clone()),
            Some("ElevenLabs rejected the API key. Check its permissions and billing.".into())
        );
        cx.update(|window, app| {
            view.update(app, |view, cx| view.pick_reader(Some(None), window, cx));
        });
        cx.update(|window, app| {
            view.update(app, |view, cx| view.toggle_preview(cx));
            window.render_frame(app);
        });
        assert_eq!(fake.0.lock().unwrap().spoken, [SAMPLE]);
        cx.update(|_, app| view.update(app, |view, cx| view.toggle_preview(cx)));
        assert_eq!(fake.0.lock().unwrap().speaking, 0);
        assert_eq!(engine.settings().unwrap().voice.read_cloud, None);
    }

    /// A settings window tall enough to click anything on it, reading with Grok TTS.
    fn grok_window(
        cx: &mut TestAppContext,
        engine: &Engine,
    ) -> (
        Entity<SettingsView>,
        gpui_kit::AnyWindowHandle,
        crate::voice::fake::Fake,
    ) {
        engine
            .set_speech_service(CloudKind::Xai, "", "", "sk-test")
            .unwrap();
        engine
            .update_settings(|s| {
                s.voice.read_aloud = true;
                s.voice.read_cloud = Some(CloudKind::Xai);
            })
            .unwrap();
        let fake = crate::voice::fake::Fake::default();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::motion::init(app);
            crate::voice::install(Arc::new(fake.clone()), app);
        });
        let mut view = None;
        let window = cx.open_window(gpui_kit::size(px(800.), px(3000.)), |window, cx| {
            let settings = cx.new(|cx| SettingsView::new(engine.clone(), None, window, cx));
            view = Some(settings.clone());
            gpui_kit::base::Root::new(settings, window, cx)
        });
        (view.unwrap(), window.into(), fake)
    }

    #[gpui_kit::test]
    fn removing_the_shared_key_is_asked_first(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let (view, window, _fake) = grok_window(cx, &engine);
        let frame = |cx: &mut TestAppContext, act: &dyn Fn(&mut Window, &mut gpui_kit::App)| {
            cx.update_window(window, |_, w, app| {
                act(w, app);
                w.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, w, app| w.render_frame(app))
                .unwrap();
        };
        let saved = || {
            engine
                .settings()
                .unwrap()
                .voice
                .service(CloudKind::Xai)
                .is_some()
        };
        frame(cx, &|w, app| {
            view.update(app, |view, cx| view.show_voice(w, cx));
        });
        frame(cx, &|w, app| {
            view.update(app, |view, cx| view.ask_for_reader(CloudKind::Xai, w, cx));
        });
        frame(cx, &|w, app| w.click("read-key-remove", app));
        cx.update_window(window, |_, w, app| assert!(w.has_active_dialog(app)))
            .unwrap();
        assert!(saved(), "asked, not removed yet");
        frame(cx, &|w, app| w.click("ok", app));
        assert!(!saved());
    }

    #[gpui_kit::test]
    fn the_note_keeps_who_pays_and_quitting_waits_for_a_sample(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let (view, window, fake) = grok_window(cx, &engine);
        fake.0.lock().unwrap().status = 401;
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| view.show_voice(w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let note = view.read_with(cx, |view, _| view.reader_note(Some(CloudKind::Xai), true));
        assert!(note.contains("sent to xAI"), "{note}");
        assert!(note.contains("rejected the API key"), "{note}");

        fake.0.lock().unwrap().status = 0;
        cx.update(|app| {
            view.update(app, |view, cx| {
                view.toggle_preview(cx);
                assert!(view.end_preview(), "its request is under way");
                assert!(!view.end_preview());
                view.toggle_preview(cx);
            });
        });
        cx.run_until_parked();
        cx.update(|app| view.update(app, |view, _| assert!(!view.end_preview())));

        // A new choice starts from its default voice, in the typed field too.
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| {
                view.voice
                    .read
                    .voice
                    .update(cx, |input, cx| input.set_value("typed", w, cx));
                view.pick_reader(Some(None), w, cx);
                assert_eq!(read_text(&view.voice.read.voice, cx), "");
            });
        })
        .unwrap();
    }
}
