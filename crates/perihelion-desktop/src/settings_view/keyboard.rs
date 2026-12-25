//! Native keyboard capture stays active only while its dedicated control has focus.
use super::*;
use crate::keybindings::{self, SHORTCUTS, Shortcut};
use gpui_kit::base::Disableable as _;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::{FocusHandle, Focusable as _, Keystroke, Role};
use perihelion_engine::SendShortcut;

pub(super) struct KeyboardEditor {
    search: Entity<InputState>,
    _search_changed: Subscription,
    _recording_subscription: Subscription,
    focus: FocusHandle,
    pub(super) pending: Option<Recording>,
}

pub(super) struct Recording {
    item: Shortcut,
    candidate: Option<String>,
    problem: Option<String>,
}

/// T3's groups of the page and the id prefixes they hold, in its order. The
/// last one takes every other shortcut.
const GROUPS: &[(&str, &[&str])] = &[
    (
        "Navigation",
        &[
            "navigation",
            "sidebar",
            "rightPanel",
            "commandPalette",
            "filePicker",
            "projectSearch",
            "editor",
        ],
    ),
    ("Threads", &["thread", "chat", "pullRequest"]),
    ("Composer", &["composer", "modelPicker"]),
    ("Terminal", &["terminal"]),
    ("Preview & diff", &["preview", "diff"]),
    ("Appearance", &["theme", "appearance"]),
    ("Other", &[]),
];

fn group_of(id: &str) -> usize {
    // Ids kept from before they followed T3's, grouped under T3's.
    let id = match id {
        "view.sidebar" => "sidebar",
        "view.terminal" => "terminal",
        "view.browser" => "preview",
        "app.commandPalette" => "commandPalette",
        "rightPanel.reopen" => "view",
        id => id,
    };
    let prefix = id.split('.').next().unwrap_or(id);
    GROUPS
        .iter()
        .position(|(_, prefixes)| prefixes.contains(&prefix))
        .unwrap_or(GROUPS.len() - 1)
}

impl KeyboardEditor {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let search = new_input(window, cx, "Find by action, ID, or key…", "");
        let search_changed = cx.subscribe(&search, |_, search, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                escape_clears(&search, cx);
                cx.notify();
            }
        });
        let focus = cx.focus_handle();
        let weak = cx.weak_entity();
        // Capture before GPUI resolves actions, so recording an existing shortcut
        // cannot open a new chat or fire the key the user is trying to replace.
        let recording_subscription = cx.intercept_keystrokes({
            let focus = focus.clone();
            move |event, window, app| {
                // Tab moves the focus; Ctrl+Tab can be recorded.
                if !focus.is_focused(window)
                    || (event.keystroke.key == "tab" && !event.keystroke.modifiers.control)
                {
                    return;
                }
                let handled = weak
                    .update(app, |this, cx| {
                        if this.tab != SettingsTab::Keybindings || this.keyboard.pending.is_none() {
                            return false;
                        }
                        this.record_key(&event.keystroke, window, cx);
                        true
                    })
                    .unwrap_or_default();
                if handled {
                    app.stop_propagation();
                }
            }
        });
        Self {
            search,
            _search_changed: search_changed,
            _recording_subscription: recording_subscription,
            focus,
            pending: None,
        }
    }
}

impl SettingsView {
    fn start_recording(&mut self, item: Shortcut, window: &mut Window, cx: &mut Context<Self>) {
        self.keyboard.pending = Some(Recording {
            item,
            candidate: None,
            problem: None,
        });
        self.notice = None;
        self.status = None;
        window.focus(&self.keyboard.focus, cx);
        cx.notify();
    }

    fn cancel_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keyboard.pending = None;
        let focus = self.keyboard.search.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn record_key(&mut self, event: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if event.key == "escape" && !event.modifiers.modified() {
            self.cancel_recording(window, cx);
            return;
        }
        if ["alt", "control", "function", "platform", "shift"].contains(&event.key.as_str()) {
            return;
        }
        let Some(recording) = self.keyboard.pending.as_mut() else {
            return;
        };
        match keybindings::capture(recording.item, event) {
            Ok(chord) => {
                recording.problem =
                    keybindings::validate(recording.item, &chord, &self.settings.keybindings, cx)
                        .err();
                recording.candidate = Some(chord);
            }
            Err(error) => {
                recording.candidate = None;
                recording.problem = Some(error.into());
            }
        }
        cx.notify();
    }

    fn persist_keybinding(
        &mut self,
        item: Shortcut,
        choice: Choice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = (|| {
            // Always validate against and patch the latest stored settings, not the
            // Settings page's snapshot. Provider/account saves keep their fields.
            let latest = self.engine.settings().map_err(|e| e.to_string())?;
            let next = match choice {
                Choice::Record => Some(
                    self.keyboard
                        .pending
                        .as_ref()
                        .and_then(|r| r.candidate.clone())
                        .ok_or("Record a key combination first.")?,
                ),
                Choice::Reset => item.default_chord().map(str::to_owned),
                Choice::Unassign => None,
            };
            if let Some(ref chord) = next {
                keybindings::validate(item, chord, &latest.keybindings, cx)?;
            }
            let latest = self
                .engine
                .update_settings(|latest| {
                    if next.as_deref() == item.default_chord() {
                        latest.keybindings.remove(item.id);
                    } else {
                        latest.keybindings.insert(item.id.into(), next);
                    }
                })
                .map_err(|e| e.to_string())?;
            self.settings =
                perihelion_engine::merge_settings(&self.saved_settings, &self.settings, &latest);
            self.saved_settings = latest.clone();
            cx.emit(SettingsEvent::KeybindingsChanged(latest.keybindings));
            Ok::<(), String>(())
        })();
        match result {
            Ok(()) => {
                self.notice = None;
                self.status = Some(format!("{} shortcut updated.", item.label).into());
                if self.keyboard.pending.is_some() {
                    self.cancel_recording(window, cx);
                }
            }
            Err(error) => {
                if matches!(choice, Choice::Record)
                    && let Some(recording) = self.keyboard.pending.as_mut()
                {
                    recording.problem = Some(error);
                } else {
                    self.notice = Some(error.into());
                }
                self.status = None;
            }
        }
        cx.notify();
    }

    pub(super) fn render_keybindings_tab(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let query = read_text(&self.keyboard.search, cx)
            .trim()
            .to_ascii_lowercase();
        let keys = keybindings::effective(&self.settings.keybindings, cx);
        let pending = self.keyboard.pending.as_ref();
        let mut found: Vec<(&str, Vec<AnyElement>)> =
            GROUPS.iter().map(|(title, _)| (*title, vec![])).collect();
        let mut recorder_shown = false;
        for item in SHORTCUTS.iter().copied() {
            let current = keys[item.id];
            if !item.matches(&query, current) {
                continue;
            }
            let row = match pending.filter(|recording| recording.item.id == item.id) {
                Some(recording) => {
                    recorder_shown = true;
                    self.recording_panel(recording, &look, cx)
                }
                None => self.shortcut_row(item, current, &look, cx),
            };
            found[group_of(item.id)].1.push(row);
        }
        for (id, label, chord) in composer_keys(self.settings.send_shortcut) {
            let listed = query.split_whitespace().all(|term| {
                [id, label, chord.as_str()]
                    .iter()
                    .any(|text| text.to_ascii_lowercase().contains(term))
            });
            if listed {
                found[group_of(id)]
                    .1
                    .push(composer_key_row(id, label, chord, &look));
            }
        }
        found.retain(|(_, rows)| !rows.is_empty());
        let find = card(
            &look,
            vec![
                div()
                    .p_3()
                    .child(
                        Input::new(&self.keyboard.search)
                            .w_full()
                            .aria_label("Find a keybinding"),
                    )
                    .into_any_element(),
            ],
        );
        let none = found.is_empty().then(|| {
            div()
                .px_4()
                .py_12()
                .text_center()
                .text_sm()
                .text_color(look.muted)
                .child("No keybindings match your search.")
                .into_any_element()
        });
        let body =
            v_flex()
                .gap_8()
                .child(find)
                // A recorder stays visible and focused when the search leaves its row out.
                .children(
                    pending.filter(|_| !recorder_shown).map(|recording| {
                        card(&look, vec![self.recording_panel(recording, &look, cx)])
                    }),
                )
                .children(found.into_iter().map(|(title, rows)| {
                    section_with_action(&look, title, None, card(&look, rows))
                }))
                .children(none.map(|none| card(&look, vec![none])))
                .into_any_element();
        vec![(
            Group::Keybindings,
            section_with_action(&look, Group::Keybindings.title(), None, body),
        )]
    }

    fn shortcut_row(
        &self,
        item: Shortcut,
        current: Option<&str>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let custom = self.settings.keybindings.contains_key(item.id);
        let assigned = current.is_some();
        let shown = current.map_or_else(|| "Unassigned".to_owned(), keybindings::display_chord);
        let key = match current.and_then(|chord| keybindings::keystroke(chord, cx)) {
            Some(key) => Kbd::new(key).into_any_element(),
            None => div()
                .text_sm()
                .text_color(look.muted)
                .child(shown.clone())
                .into_any_element(),
        };
        let view = cx.weak_entity();
        let menu = Button::new(SharedString::from(format!("shortcut-menu-{}", item.id)))
            .small()
            .ghost()
            .icon(IconName::Ellipsis)
            .accessibility_label(format!("More for {}", item.label))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let act = |choice| {
                    let view = view.clone();
                    move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                        let _ = view.update(cx, |this, cx| {
                            this.persist_keybinding(item, choice, window, cx)
                        });
                    }
                };
                menu.when(custom, |menu| {
                    menu.item(PopupMenuItem::new("Reset to default").on_click(act(Choice::Reset)))
                })
                .when(assigned, |menu| {
                    menu.item(PopupMenuItem::new("Unassign").on_click(act(Choice::Unassign)))
                })
            });
        h_flex()
            .px_4()
            .py_3()
            .gap_1p5()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().text_sm().font_medium().child(item.label))
                            .when(custom, |row| {
                                row.child(
                                    div()
                                        .px_1p5()
                                        .rounded(px(4.))
                                        .border_1()
                                        .border_color(look.border)
                                        .text_xs()
                                        .text_color(look.muted)
                                        .child("Custom"),
                                )
                            }),
                    )
                    .children(item.place.when().map(|when| {
                        div()
                            .text_xs()
                            .text_color(look.muted)
                            .child(format!("When: {when}"))
                    }))
                    .when(!assigned, |column| {
                        column.child(
                            div().text_xs().text_color(look.muted).child(
                                "No keyboard shortcut assigned. Click Unassigned to set one.",
                            ),
                        )
                    }),
            )
            .child(menu)
            .child(
                Button::new(SharedString::from(format!("record-shortcut-{}", item.id)))
                    .small()
                    .ghost()
                    .accessibility_label(format!("Edit shortcut for {}: {shown}", item.label))
                    .child(key)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_recording(item, window, cx)
                    })),
            )
            .into_any_element()
    }

    fn recording_panel(
        &self,
        recording: &Recording,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let item = recording.item;
        let candidate = recording
            .candidate
            .as_deref()
            .map(keybindings::display_chord);
        let problem = recording.problem.clone();
        let can_save = candidate.is_some() && problem.is_none();
        v_flex()
            .gap_2()
            .p_4()
            .child(div().text_sm().font_medium().child(item.label))
            .child(
                div()
                    .id("shortcut-recording-control")
                    .track_focus(&self.keyboard.focus)
                    .tab_index(0)
                    .role(Role::Group)
                    .aria_label("Record keyboard shortcut")
                    .on_click(
                        cx.listener(|this, _, window, cx| window.focus(&this.keyboard.focus, cx)),
                    )
                    .px_3()
                    .py_2()
                    .border_1()
                    .border_color(look.accent)
                    .rounded(look.radius)
                    .font_family(look.mono.clone())
                    .text_sm()
                    .child(candidate.unwrap_or_else(|| "Press a key combination…".to_owned())),
            )
            .child(div().text_xs().text_color(look.muted).child(format!(
                "One {} combination, optionally with Shift. Esc cancels.",
                keybindings::primary_label()
            )))
            .when_some(problem, |panel, problem| {
                panel.child(div().text_sm().text_color(cx.theme().danger).child(problem))
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("save-recorded-shortcut")
                            .small()
                            .outline()
                            .label("Save")
                            .disabled(!can_save)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.persist_keybinding(item, Choice::Record, window, cx)
                            })),
                    )
                    .child(
                        Button::new("cancel-recorded-shortcut")
                            .small()
                            .ghost()
                            .label("Cancel")
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.cancel_recording(window, cx)
                                }),
                            ),
                    ),
            )
            .into_any_element()
    }
}

/// The composer's own send keys. They follow Settings → Send shortcut and
/// cannot be recorded here.
fn composer_keys(send: SendShortcut) -> [(&'static str, &'static str, String); 3] {
    let main = keybindings::primary_label();
    let modifier_sends = send == SendShortcut::CmdEnter;
    let chord = if modifier_sends {
        format!("{main}+Shift+Enter")
    } else {
        format!("{main}+Enter")
    };
    [
        (
            "composer.sendAlternate",
            "Composer: Opposite Queue or Steer Action",
            chord.clone(),
        ),
        (
            "composer.sendBackground",
            "Composer: Start in Background",
            chord.clone(),
        ),
        (
            "composer.sendAndNextThread",
            "Composer: Send and Go to Next Thread",
            chord,
        ),
    ]
}

fn composer_key_row(
    id: &'static str,
    label: &'static str,
    chord: String,
    look: &Look,
) -> AnyElement {
    h_flex()
        .px_4()
        .py_3()
        .gap_2()
        .items_center()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().text_sm().font_medium().child(label))
                .child(
                    div()
                        .font_family(look.mono.clone())
                        .text_xs()
                        .text_color(look.muted)
                        .child(id),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(look.muted)
                        .child("Follows the send shortcut"),
                ),
        )
        .child(
            div()
                .text_xs()
                .font_family(look.mono.clone())
                .text_color(look.fg)
                .px_2()
                .child(chord),
        )
        .into_any_element()
}

#[derive(Clone, Copy)]
enum Choice {
    Record,
    Unassign,
    Reset,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{self, KEY_CONTEXT, NewChat};
    use gpui_kit::{
        KeyContext, TestAppContext, WindowHandle, base::Root, size, test::TestWindowExt as _,
    };

    struct Host {
        settings: Entity<SettingsView>,
        _changes: Subscription,
        hits: usize,
        focus: FocusHandle,
    }
    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .key_context(KEY_CONTEXT)
                .track_focus(&self.focus)
                .on_action(cx.listener(|this, _: &NewChat, _, _| this.hits += 1))
                .child(self.settings.clone())
        }
    }

    fn frame(
        cx: &mut TestAppContext,
        handle: WindowHandle<Root>,
        check: impl FnOnce(&mut Window, &mut App),
    ) {
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            check(window, app);
        })
        .unwrap();
    }

    /// Picks an item of the "…" menu a click just opened.
    fn choose(cx: &mut TestAppContext, handle: WindowHandle<Root>, label: &str) {
        frame(cx, handle, |window, app| {
            choose_menu_item(window, label, app)
        });
        cx.run_until_parked();
    }

    fn primary(chord: &str) -> String {
        format!(
            "{}-{chord}",
            keybindings::primary_label().to_ascii_lowercase()
        )
    }

    #[gpui_kit::test]
    fn settings_records_searches_rejects_conflicts_and_rebinds_without_a_restart(
        cx: &mut TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let mut host = None;
        cx.update(|app| {
            gpui_kit::init(app);
            workspace::init(app);
        });
        let handle = cx.open_window(size(px(1110.), px(950.)), |window, app| {
            let settings =
                app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            let entity = app.new(|cx| Host {
                _changes: cx.subscribe(&settings, |_, _, event: &SettingsEvent, cx| {
                    if let SettingsEvent::KeybindingsChanged(keys) = event {
                        keybindings::install(keys, cx);
                    }
                }),
                focus: cx.focus_handle(),
                settings,
                hits: 0,
            });
            host = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let host = host.unwrap();
        let settings = cx.update(|app| host.read(app).settings.clone());
        frame(cx, handle, |w, app| {
            w.click("tab-Keybindings", app);
            w.render_frame(app);
            assert!(w.try_find("record-shortcut-chat.new").is_some());
            let search = settings.read(app).keyboard.search.clone();
            search.update(app, |input, cx| input.set_value("chat.new", w, cx));
            w.render_frame(app);
            assert!(w.try_find("record-shortcut-chat.new").is_some());
            assert!(w.try_find("record-shortcut-view.terminal").is_none());
            w.click("record-shortcut-chat.new", app);
            w.render_frame(app);
            assert!(settings.read(app).keyboard.focus.is_focused(w));
        });
        frame(cx, handle, |w, app| {
            w.press(&primary("j"), app);
            assert!(
                settings
                    .read(app)
                    .keyboard
                    .pending
                    .as_ref()
                    .unwrap()
                    .problem
                    .as_ref()
                    .unwrap()
                    .contains("Terminal: Toggle")
            );
            w.press(&primary("v"), app);
            assert!(
                settings
                    .read(app)
                    .keyboard
                    .pending
                    .as_ref()
                    .unwrap()
                    .problem
                    .as_ref()
                    .unwrap()
                    .contains("reserved")
            );
            w.press(&primary("n"), app);
            assert_eq!(
                host.read(app).hits,
                0,
                "recording cannot dispatch the old action"
            );
            w.press("escape", app);
            assert!(settings.read(app).keyboard.pending.is_none());
            assert!(engine.settings().unwrap().keybindings.is_empty());
            w.render_frame(app);
            w.click("record-shortcut-chat.new", app);
            w.render_frame(app);
            w.press(&primary("shift-r"), app);
            assert!(
                settings
                    .read(app)
                    .keyboard
                    .pending
                    .as_ref()
                    .unwrap()
                    .problem
                    .is_none()
            );
        });
        let mut prefs = engine.settings().unwrap();
        prefs.font_size = 17;
        prefs.default_model_id = Some("synthetic-provider-choice".into());
        engine.save_settings(&prefs).unwrap();
        frame(cx, handle, |w, app| {
            w.press("tab", app);
            assert!(!settings.read(app).keyboard.focus.is_focused(w));
            w.press("enter", app);
        });
        frame(cx, handle, |w, app| {
            let saved = Engine::open(data.path()).unwrap().settings().unwrap();
            assert_eq!(saved.font_size, 17);
            assert_eq!(
                saved.default_model_id.as_deref(),
                Some("synthetic-provider-choice")
            );
            assert_eq!(
                saved.keybindings["chat.new"].as_deref(),
                Some("mod-shift-r")
            );
            // The palette uses this same context lookup to build Kbd hints.
            let context = KeyContext::parse(KEY_CONTEXT).unwrap();
            let binding = w
                .highest_precedence_binding_for_action_in_context(&NewChat, context)
                .unwrap();
            assert_eq!(binding.keystrokes()[0].key(), "r");
            assert!(binding.keystrokes()[0].modifiers().shift);
            w.focus(&host.read(app).focus.clone(), app);
            w.press(&primary("n"), app);
            assert_eq!(host.read(app).hits, 0);
            w.press(&primary("shift-r"), app);
            assert_eq!(host.read(app).hits, 1);
            w.click("shortcut-menu-chat.new", app);
        });
        choose(cx, handle, "Unassign");
        frame(cx, handle, |w, app| {
            assert!(
                w.highest_precedence_binding_for_action_in_context(
                    &NewChat,
                    KeyContext::parse(KEY_CONTEXT).unwrap()
                )
                .is_none()
            );
            w.focus(&host.read(app).focus.clone(), app);
            w.press(&primary("shift-r"), app);
            assert_eq!(host.read(app).hits, 1);
            assert_eq!(engine.settings().unwrap().keybindings["chat.new"], None);
            w.click("shortcut-menu-chat.new", app);
        });
        choose(cx, handle, "Reset to default");
        frame(cx, handle, |w, app| {
            w.focus(&host.read(app).focus.clone(), app);
            w.press(&primary("n"), app);
            assert_eq!(host.read(app).hits, 2);
            assert!(engine.settings().unwrap().keybindings.is_empty());
        });
    }

    #[gpui_kit::test]
    fn persisted_keybindings_fall_back_safely_and_do_not_duplicate_component_bindings(
        cx: &mut TestAppContext,
    ) {
        cx.update(|app| {
            gpui_kit::init(app);
            workspace::init(app);
            let maps = app.key_bindings();
            let original = maps.borrow().bindings().len();
            let both = keybindings::Overrides::from([
                ("chat.new".into(), Some("mod-shift-r".into())),
                ("view.sidebar".into(), Some("mod-shift-r".into())),
                ("view.terminal".into(), Some("mod-v".into())),
                (
                    "view.appearance".into(),
                    Some("mod-shift--unsafe value".into()),
                ),
                ("permission.allow".into(), Some("mod-u".into())),
                ("future.command".into(), None),
            ]);
            let chosen = keybindings::effective(&both, app);
            assert_eq!(chosen["chat.new"], Some("mod-n"));
            assert_eq!(chosen["view.sidebar"], Some("mod-b"));
            assert_eq!(chosen["view.terminal"], Some("mod-j"));
            assert_eq!(chosen["view.appearance"], None);
            assert!(!chosen.contains_key("permission.allow"));
            keybindings::install(&both, app);
            keybindings::install(&both, app);
            assert_eq!(maps.borrow().bindings().len(), original);
            let assigned = keybindings::Overrides::from([
                ("chat.new".into(), None),
                ("view.sidebar".into(), Some("mod-n".into())),
            ]);
            let new_chat = SHORTCUTS
                .iter()
                .find(|item| item.id == "chat.new")
                .copied()
                .unwrap();
            let reset =
                keybindings::validate(new_chat, new_chat.default, &assigned, app).unwrap_err();
            assert!(reset.contains("Sidebar: Toggle"));
        });
    }
}
