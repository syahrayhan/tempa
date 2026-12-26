//! Native keyboard capture stays active only while its dedicated control has focus.
use super::*;
use crate::keybindings::{self, SHORTCUTS, Shortcut};
use crate::keybindings_file::{self, Edit};
use crate::workspace::open_in;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::{FocusHandle, Focusable as _, Keystroke, Role};
use perihelion_engine::{KeyRule, SendShortcut, When, keybindings_text};

pub(super) struct KeyboardEditor {
    search: Entity<InputState>,
    _search_changed: Subscription,
    _recording_subscription: Subscription,
    focus: FocusHandle,
    pub(super) pending: Option<Recording>,
    condition: Option<Condition>,
}

pub(super) struct Recording {
    item: Shortcut,
    /// The rule of the row, `None` for one that shows a default.
    old: Option<KeyRule>,
    /// Whether the key is added beside the others.
    add: bool,
    candidate: Option<String>,
    problem: Option<String>,
}

/// The condition of a row, while it is edited.
struct Condition {
    item: Shortcut,
    old: Option<KeyRule>,
    input: Entity<InputState>,
    _changed: Subscription,
}

/// What a condition typed in the field comes to.
fn typed_condition(text: &str) -> Result<Option<When>, &'static str> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    When::parse(text)
        .map(Some)
        .ok_or("Use names with !, &&, || and parentheses, such as terminalOpen && !terminalFocus.")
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
            condition: None,
        }
    }
}

impl SettingsView {
    fn start_recording(
        &mut self,
        item: Shortcut,
        old: Option<KeyRule>,
        add: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        keybindings_file::load(&self.engine, cx);
        self.keyboard.condition = None;
        self.keyboard.pending = Some(Recording {
            item,
            old,
            add,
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
                    keybindings::validate(recording.item, &chord, keybindings_file::rules(cx), cx)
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

    fn edit_condition(
        &mut self,
        item: Shortcut,
        old: Option<KeyRule>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = match &old {
            Some(rule) => rule.when.as_ref().map(When::to_string),
            None => item.place.when_expression().map(str::to_owned),
        };
        let input = new_input(window, cx, "Condition", &now.unwrap_or_default());
        let changed = cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        window.focus(&input.read(cx).focus_handle(cx), cx);
        self.keyboard.pending = None;
        self.keyboard.condition = Some(Condition {
            item,
            old,
            input,
            _changed: changed,
        });
        self.notice = None;
        self.status = None;
        cx.notify();
    }

    fn persist_keybinding(
        &mut self,
        item: Shortcut,
        old: Option<KeyRule>,
        choice: Choice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = (|| {
            // Always check against the file as it is now, not as the page drew it.
            keybindings_file::load(&self.engine, cx);
            let text = keybindings_text(&keybindings_file::path(&self.engine));
            keybindings_file::apply(&self.engine, text, cx);
            let rules = keybindings_file::rules(cx).to_vec();
            let edit = match choice {
                Choice::Record => {
                    let recording = self.keyboard.pending.as_ref();
                    let chord = recording
                        .and_then(|r| r.candidate.clone())
                        .ok_or("Record a key combination first.")?;
                    keybindings::validate(item, &chord, &rules, cx)?;
                    if recording.is_some_and(|recording| recording.add) {
                        Edit::Add { chord }
                    } else {
                        Edit::Key { old, chord }
                    }
                }
                Choice::Condition => {
                    let typed = self.keyboard.condition.as_ref();
                    let typed = typed.ok_or("No condition is being edited.")?;
                    let when = typed_condition(typed.input.read(cx).value().as_ref())?;
                    Edit::When { old, when }
                }
                Choice::Reset => {
                    if let Some(chord) = item.default_chord() {
                        keybindings::validate(item, chord, &rules, cx)?;
                    }
                    Edit::Reset
                }
                Choice::Unassign => Edit::Unassign { old },
            };
            keybindings_file::change(&self.engine, item, edit, cx)
        })();
        match result {
            Ok(()) => {
                self.notice = None;
                self.status = Some(format!("{} shortcut updated.", item.label).into());
                if matches!(choice, Choice::Condition) {
                    self.keyboard.condition = None;
                }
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

    /// Opens `keybindings.json` in the editor picked for chats, or the system's.
    fn open_keybindings_file(&mut self, cx: &mut Context<Self>) {
        let file = keybindings_file::path(&self.engine);
        if !file.exists()
            && let Err(error) = perihelion_engine::change_keybindings(&file, |_| Ok(()))
        {
            self.notice = Some(error.into());
            return cx.notify();
        }
        let editors = open_in::installed();
        let preferred = self.settings.preferred_editor.as_deref();
        let Some((_, editor)) = (editors.iter())
            .find(|(editor, _)| Some(editor.label) == preferred)
            .or(editors.first())
        else {
            return cx.open_with_system(&file);
        };
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move { open_in::open(editor, &file) })
                .await;
            if let Err(error) = opened {
                let _ = this.update(cx, |this, cx| {
                    this.notice = Some(format!("Couldn't open keybindings.json: {error}").into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn render_keybindings_tab(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let query = read_text(&self.keyboard.search, cx)
            .trim()
            .to_ascii_lowercase();
        let rules = keybindings_file::rules(cx).to_vec();
        let rules = rules.as_slice();
        let keys = keybindings::effective(rules);
        let pending = self.keyboard.pending.as_ref();
        let condition = self.keyboard.condition.as_ref();
        let mut found: Vec<(&str, Vec<AnyElement>)> =
            GROUPS.iter().map(|(title, _)| (*title, vec![])).collect();
        let mut recorder_shown = false;
        for item in SHORTCUTS.iter().copied() {
            let own = keybindings::rules_of(item, rules);
            // A row per rule, as T3; a command without one shows its default.
            let rows: Vec<Option<&KeyRule>> = if own.is_empty() {
                vec![None]
            } else {
                own.into_iter().map(Some).collect()
            };
            for (n, rule) in rows.into_iter().enumerate() {
                let current = match rule {
                    Some(rule) => (!keybindings::is_off(rule)).then_some(rule.chord.as_str()),
                    None => keys[item.id].as_deref(),
                };
                if !item.matches(&query, current) {
                    continue;
                }
                let recording = pending.filter(|recording| {
                    recording.item.id == item.id
                        && (recording.old.as_ref() == rule || recording.add && n == 0)
                });
                let typing = condition
                    .filter(|typing| typing.item.id == item.id && typing.old.as_ref() == rule);
                let row = if let Some(recording) = recording {
                    recorder_shown = true;
                    self.recording_panel(recording, &look, cx)
                } else if let Some(typing) = typing {
                    self.condition_panel(typing, &look, cx)
                } else {
                    self.shortcut_row(item, rule, n, current, &look, cx)
                };
                found[group_of(item.id)].1.push(row);
            }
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
        let problems = keybindings_file::problems(cx);
        let find =
            card(
                &look,
                vec![
                    v_flex()
                        .p_3()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div().flex_1().child(
                                        Input::new(&self.keyboard.search)
                                            .w_full()
                                            .aria_label("Find a keybinding"),
                                    ),
                                )
                                .child(
                                    Button::new("open-keybindings-file")
                                        .small()
                                        .outline()
                                        .label("Open file")
                                        .tooltip("Open keybindings.json")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_keybindings_file(cx)
                                        })),
                                ),
                        )
                        .children(problems.into_iter().map(|problem| {
                            div().text_xs().text_color(cx.theme().danger).child(problem)
                        }))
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
        rule: Option<&KeyRule>,
        n: usize,
        current: Option<&str>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let custom = rule.is_some();
        let suffix = if n == 0 {
            item.id.to_owned()
        } else {
            format!("{}-{n}", item.id)
        };
        // A rule says its own condition; the default is said in words.
        let when_line = match rule {
            Some(rule)
                if !keybindings::is_off(rule) && !keybindings::is_default_when(item, rule) =>
            {
                Some(
                    rule.when
                        .as_ref()
                        .map_or_else(|| "Anywhere".to_owned(), When::to_string),
                )
            }
            _ => item.place.when().map(str::to_owned),
        };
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
        let old = rule.cloned();
        let menu = Button::new(SharedString::from(format!("shortcut-menu-{suffix}")))
            .small()
            .ghost()
            .icon(IconName::Ellipsis)
            .accessibility_label(format!("More for {}", item.label))
            .dropdown_menu_with_anchor(Anchor::TopRight, {
                let old = old.clone();
                move |menu, _, _| {
                    let act = |choice| {
                        let (view, old) = (view.clone(), old.clone());
                        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                            let _ = view.update(cx, |this, cx| {
                                this.persist_keybinding(item, old.clone(), choice, window, cx)
                            });
                        }
                    };
                    let condition = {
                        let (view, old) = (view.clone(), old.clone());
                        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                            let _ = view.update(cx, |this, cx| {
                                this.edit_condition(item, old.clone(), window, cx)
                            });
                        }
                    };
                    let another = {
                        let view = view.clone();
                        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                            let _ = view.update(cx, |this, cx| {
                                this.start_recording(item, None, true, window, cx)
                            });
                        }
                    };
                    menu.when(custom, |menu| {
                        menu.item(
                            PopupMenuItem::new("Reset to default").on_click(act(Choice::Reset)),
                        )
                    })
                    .when(assigned, |menu| {
                        menu.item(PopupMenuItem::new("Unassign").on_click(act(Choice::Unassign)))
                            .item(PopupMenuItem::new("Edit condition…").on_click(condition))
                            .item(PopupMenuItem::new("Add another shortcut").on_click(another))
                    })
                }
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
                    .children(when_line.map(|when| {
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
                Button::new(SharedString::from(format!("record-shortcut-{suffix}")))
                    .small()
                    .ghost()
                    .accessibility_label(format!("Edit shortcut for {}: {shown}", item.label))
                    .child(key)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_recording(item, old.clone(), false, window, cx)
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
        let old = recording.old.clone();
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
                                this.persist_keybinding(
                                    item,
                                    old.clone(),
                                    Choice::Record,
                                    window,
                                    cx,
                                )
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

impl SettingsView {
    fn condition_panel(
        &self,
        typing: &Condition,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let item = typing.item;
        let old = typing.old.clone();
        let typed = typed_condition(typing.input.read(cx).value().as_ref());
        let unknown: Vec<String> = typed
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map(|when| {
                (when.names().into_iter())
                    .map(|(name, _)| name)
                    .filter(|name| {
                        !keybindings::FOCUS_NAMES.contains(name)
                            && !keybindings::STATE_NAMES.contains(name)
                            && !matches!(*name, "true" | "false")
                    })
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let names = [keybindings::FOCUS_NAMES, keybindings::STATE_NAMES].concat();
        v_flex()
            .gap_2()
            .p_4()
            .child(div().text_sm().font_medium().child(item.label))
            .child(Input::new(&typing.input).w_full().aria_label("Condition"))
            .child(div().text_xs().text_color(look.muted).child(format!(
                "Empty works everywhere. Names: {}.",
                names.join(", ")
            )))
            .when_some(typed.as_ref().err(), |panel, problem| {
                panel.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(*problem),
                )
            })
            .when(!unknown.is_empty(), |panel| {
                panel.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().warning)
                        .child(format!("Unknown names never hold: {}.", unknown.join(", "))),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("save-shortcut-condition")
                            .small()
                            .outline()
                            .label("Save")
                            .disabled(typed.is_err())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.persist_keybinding(
                                    item,
                                    old.clone(),
                                    Choice::Condition,
                                    window,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new("cancel-shortcut-condition")
                            .small()
                            .ghost()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.keyboard.condition = None;
                                cx.notify();
                            })),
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
    Condition,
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
        let engine = Engine::in_memory(data.path()).unwrap();
        let mut host = None;
        cx.update(|app| {
            gpui_kit::init(app);
            workspace::init(app);
        });
        let handle = cx.open_window(size(px(1110.), px(950.)), |window, app| {
            let settings =
                app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            let entity = app.new(|cx| Host {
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
            assert_eq!(written(&engine), None);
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
            let saved = engine.settings().unwrap();
            assert_eq!(saved.font_size, 17);
            assert_eq!(
                saved.default_model_id.as_deref(),
                Some("synthetic-provider-choice")
            );
            assert_eq!(
                written(&engine),
                Some(
                    r#"[{"key":"mod+shift+r","command":"chat.new","when":"!terminalFocus"}]"#
                        .into()
                )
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
            assert_eq!(
                written(&engine),
                Some(r#"[{"key":"mod+n","command":"chat.new","when":"false"}]"#.into())
            );
            w.click("shortcut-menu-chat.new", app);
        });
        choose(cx, handle, "Reset to default");
        frame(cx, handle, |w, app| {
            w.focus(&host.read(app).focus.clone(), app);
            w.press(&primary("n"), app);
            assert_eq!(host.read(app).hits, 2);
            assert_eq!(written(&engine), Some("[]".into()));
        });
    }

    /// The entries of the file, on one line.
    fn written(engine: &Engine) -> Option<String> {
        let text = std::fs::read_to_string(keybindings_file::path(engine)).ok()?;
        let entries: serde_json::Value = serde_json::from_str(&text).unwrap();
        Some(entries.to_string())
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
            let both = keybindings::rules_from(&both).0;
            let chosen = keybindings::effective(&both);
            // Of two rules for one key the later wins, as in the file.
            assert_eq!(chosen["chat.new"].as_deref(), Some("mod-shift-r"));
            assert_eq!(chosen["view.sidebar"].as_deref(), Some("mod-shift-r"));
            assert_eq!(chosen["view.terminal"].as_deref(), Some("mod-j"));
            assert_eq!(chosen["view.appearance"], None);
            assert!(!chosen.contains_key("permission.allow"));
            keybindings::install(&both, app);
            let installed = maps.borrow().bindings().len();
            keybindings::install(&both, app);
            assert_eq!(maps.borrow().bindings().len(), installed);
            keybindings::install(&[], app);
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
            let assigned = keybindings::rules_from(&assigned).0;
            let reset =
                keybindings::validate(new_chat, new_chat.default, &assigned, app).unwrap_err();
            assert!(reset.contains("Sidebar: Toggle"));
        });
    }
}
