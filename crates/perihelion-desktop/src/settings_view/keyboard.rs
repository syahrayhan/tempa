//! Native keyboard capture stays active only while its dedicated control has focus.
use super::key_conditions::{self, typed_condition};
use super::*;
use crate::keybindings::{self, SHORTCUTS, Shortcut};
use crate::keybindings_file::{self, Edit};
use crate::workspace::open_in;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::searchable_list::{SearchableListItem, SearchableVec};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::{FocusHandle, Focusable as _, Keystroke, Role};
use perihelion_engine::{KeyRule, When, keybindings_text};

pub(super) struct KeyboardEditor {
    search: Entity<InputState>,
    _search_changed: Subscription,
    _recording_subscription: Subscription,
    focus: FocusHandle,
    pub(super) pending: Option<Recording>,
    condition: Option<Condition>,
    adding: Option<Adding>,
}

pub(super) struct Recording {
    item: Shortcut,
    /// The rule of the row, `None` for one that shows a default.
    old: Option<KeyRule>,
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

/// The row of "Add keybinding", until it is saved or cancelled.
struct Adding {
    command: Entity<SelectState<SearchableVec<Command>>>,
    item: Option<Shortcut>,
    chord: Option<String>,
    problem: Option<String>,
    recording: bool,
    condition: Entity<InputState>,
    _subscriptions: [Subscription; 2],
}

/// One row of the command picker: the command and the keys it has.
#[derive(Clone)]
struct Command {
    id: &'static str,
    title: SharedString,
}

impl SearchableListItem for Command {
    type Value = &'static str;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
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
                        let adding = this.keyboard.adding.as_ref();
                        let recording = this.keyboard.pending.is_some()
                            || adding.is_some_and(|adding| adding.recording);
                        if this.tab != SettingsTab::Keybindings || !recording {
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
            adding: None,
        }
    }
}

impl SettingsView {
    fn start_recording(
        &mut self,
        item: Shortcut,
        old: Option<KeyRule>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        keybindings_file::load(&self.engine, cx);
        self.keyboard.condition = None;
        self.keyboard.adding = None;
        self.keyboard.pending = Some(Recording {
            item,
            old,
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
        let escape = event.key == "escape" && !event.modifiers.modified();
        if ["alt", "control", "function", "platform", "shift"].contains(&event.key.as_str()) {
            return;
        }
        let item = match &self.keyboard.pending {
            Some(_) if escape => return self.cancel_recording(window, cx),
            Some(recording) => recording.item,
            None => match self.keyboard.adding.as_mut() {
                Some(adding) if escape => {
                    adding.recording = false;
                    return cx.notify();
                }
                Some(Adding {
                    item: Some(item), ..
                }) => *item,
                _ => return,
            },
        };
        // A clash is only warned about: the later rule wins, as in T3 Code.
        let taken = keybindings::capture(item, event)
            .map_err(str::to_owned)
            .and_then(|chord| keybindings::allowed(item, &chord, cx).map(|()| chord));
        let (chord, problem) = match taken {
            Ok(chord) => (Some(chord), None),
            Err(problem) => (None, Some(problem)),
        };
        if let Some(recording) = self.keyboard.pending.as_mut() {
            (recording.candidate, recording.problem) = (chord, problem);
        } else if let Some(adding) = self.keyboard.adding.as_mut() {
            (adding.chord, adding.problem) = (chord, problem);
            adding.recording = false;
        }
        cx.notify();
    }

    fn start_adding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        keybindings_file::load(&self.engine, cx);
        let rules = keybindings_file::rules(cx).to_vec();
        let keys = keybindings::effective(&rules);
        let commands: Vec<Command> = SHORTCUTS
            .iter()
            .map(|item| Command {
                id: item.id,
                title: match keys[item.id].as_deref() {
                    Some(chord) => {
                        format!("{}  {}", item.label, keybindings::display_chord(chord))
                    }
                    None => item.label.to_owned(),
                }
                .into(),
            })
            .collect();
        let command = cx.new(|cx| {
            SelectState::new(SearchableVec::new(commands), None, window, cx).searchable(true)
        });
        let picked = cx.subscribe(
            &command,
            |this, _, event: &SelectEvent<SearchableVec<Command>>, cx| {
                let SelectEvent::Confirm(id) = event;
                if let Some(adding) = this.keyboard.adding.as_mut() {
                    adding.item = id.and_then(keybindings::item_for);
                    // A recorded key may not suit the other command.
                    (adding.chord, adding.problem, adding.recording) = (None, None, false);
                    cx.notify();
                }
            },
        );
        let condition = new_input(window, cx, "Always", "");
        let changed = cx.subscribe(&condition, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        self.keyboard.pending = None;
        self.keyboard.condition = None;
        self.keyboard.adding = Some(Adding {
            command,
            item: None,
            chord: None,
            problem: None,
            recording: false,
            condition,
            _subscriptions: [picked, changed],
        });
        (self.notice, self.status) = (None, None);
        cx.notify();
    }

    fn save_added(&mut self, cx: &mut Context<Self>) {
        let result = (|| {
            let adding = self.keyboard.adding.as_ref().ok_or("Nothing to add.")?;
            let item = adding.item.ok_or("Choose a command first.")?;
            let chord = adding
                .chord
                .clone()
                .ok_or("Record a key combination first.")?;
            let when = typed_condition(adding.condition.read(cx).value().as_ref())?;
            keybindings_file::load(&self.engine, cx);
            keybindings::allowed(item, &chord, cx)?;
            let edit = Edit::Add { chord, when };
            keybindings_file::change(&self.engine, item, edit, cx).map(|()| item)
        })();
        match result {
            Ok(item) => {
                self.keyboard.adding = None;
                self.notice = None;
                self.status = Some(format!("{} shortcut added.", item.label).into());
            }
            Err(error) => (self.notice, self.status) = (Some(error.into()), None),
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
            None => item.default_when().as_ref().map(When::to_string),
        };
        let input = new_input(window, cx, "Always", &now.unwrap_or_default());
        let changed = cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        window.focus(&input.read(cx).focus_handle(cx), cx);
        self.keyboard.pending = None;
        self.keyboard.adding = None;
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
                    keybindings::allowed(item, &chord, cx)?;
                    Edit::Key { old, chord }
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
                Choice::Remove => Edit::Remove {
                    old: old.ok_or("That rule is not in the file.")?,
                },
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
        let bound = keybindings::resolve(rules);
        let pending = self.keyboard.pending.as_ref();
        let condition = self.keyboard.condition.as_ref();
        let mut found: Vec<(&str, Vec<AnyElement>)> =
            GROUPS.iter().map(|(title, _)| (*title, vec![])).collect();
        let mut recorder_shown = false;
        let send = self.settings.send_shortcut;
        for item in (SHORTCUTS.iter().copied()).chain(crate::script_keys::listed(&self.engine)) {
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
                let current = current.map(|chord| keybindings::as_sent(item, chord, send));
                if !item.matches(&query, current) {
                    continue;
                }
                let recording = pending.filter(|recording| {
                    recording.item.id == item.id && recording.old.as_ref() == rule
                });
                let typing = condition
                    .filter(|typing| typing.item.id == item.id && typing.old.as_ref() == rule);
                let row = if let Some(recording) = recording {
                    recorder_shown = true;
                    self.recording_panel(recording, &look, cx)
                } else if let Some(typing) = typing {
                    self.condition_panel(typing, &look, cx)
                } else {
                    let when = match rule {
                        Some(rule) => rule.when.clone(),
                        None => item.default_when(),
                    };
                    let others = current.map_or_else(Vec::new, |chord| {
                        key_conditions::clashes(&bound, Some(item), chord, when.as_ref())
                    });
                    self.shortcut_row(item, rule, n, current, &others, &look, cx)
                };
                found[group_of(item.id)].1.push(row);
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
                                    Button::new("add-keybinding")
                                        .small()
                                        .outline()
                                        .icon(IconName::Plus)
                                        .label("Add keybinding")
                                        .disabled(self.keyboard.adding.is_some())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.start_adding(window, cx)
                                        })),
                                )
                                .child(
                                    Button::new("open-keybindings-file")
                                        .small()
                                        .outline()
                                        .icon(IconName::FileBraces)
                                        .accessibility_label("Open keybindings.json")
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
        let adding = self.keyboard.adding.as_ref().map(|adding| {
            let row = self.adding_row(adding, &bound, &look, cx);
            card(&look, vec![row])
        });
        let body =
            v_flex()
                .gap_8()
                .child(find)
                .children(adding)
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

    #[allow(clippy::too_many_arguments)]
    fn shortcut_row(
        &self,
        item: Shortcut,
        rule: Option<&KeyRule>,
        n: usize,
        current: Option<&str>,
        others: &[&str],
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let custom = rule.is_some();
        let suffix = if n == 0 {
            item.id.to_owned()
        } else {
            format!("{}-{n}", item.id)
        };
        let when = match rule {
            Some(rule) => rule.when.clone(),
            None => item.default_when(),
        };
        let written = when
            .as_ref()
            .map_or_else(|| "Always".to_owned(), When::to_string);
        let unknown = when
            .as_ref()
            .map_or_else(Vec::new, key_conditions::unknown_names);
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
        let reset = custom && item.default_chord().is_some();
        let unassign = !custom && assigned;
        let remove = custom && assigned;
        let menu = (reset || unassign || remove).then(|| {
            Button::new(SharedString::from(format!("shortcut-menu-{suffix}")))
                .small()
                .ghost()
                .icon(IconName::Ellipsis)
                .accessibility_label(format!("Actions for {}", item.label))
                .dropdown_menu_with_anchor(Anchor::TopRight, {
                    let old = old.clone();
                    move |mut menu, _, _| {
                        let rows = [
                            (reset, "Reset to default", Choice::Reset),
                            (unassign, "Unassign", Choice::Unassign),
                            (remove, "Remove", Choice::Remove),
                        ];
                        for (_, label, choice) in rows.into_iter().filter(|row| row.0) {
                            let (view, old) = (view.clone(), old.clone());
                            menu = menu.item(PopupMenuItem::new(label).on_click(
                                move |_, window, cx| {
                                    let _ = view.update(cx, |this, cx| {
                                        this.persist_keybinding(
                                            item,
                                            old.clone(),
                                            choice,
                                            window,
                                            cx,
                                        )
                                    });
                                },
                            ));
                        }
                        menu
                    }
                })
        });
        let condition_of = old.clone();
        let condition = assigned.then(|| {
            h_flex()
                .gap_1()
                .items_center()
                .child(
                    Button::new(SharedString::from(format!("shortcut-when-{suffix}")))
                        .xsmall()
                        .ghost()
                        .accessibility_label(format!("Edit when clause for {}", item.label))
                        .child(
                            div()
                                .text_xs()
                                .text_color(look.muted)
                                .child(format!("When {written}")),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.edit_condition(item, condition_of.clone(), window, cx)
                        })),
                )
                .children(key_conditions::unknown_warning(
                    format!("shortcut-unknown-{suffix}"),
                    &unknown,
                    cx,
                ))
        });
        let clash = (!others.is_empty()).then(|| {
            key_conditions::warning(
                format!("shortcut-clash-{suffix}"),
                key_conditions::clash_text(others),
                cx,
            )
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
                    .children(condition)
                    .when(!assigned, |column| {
                        column.child(
                            div().text_xs().text_color(look.muted).child(
                                "No keyboard shortcut assigned. Click Unassigned to set one.",
                            ),
                        )
                    }),
            )
            .children(clash)
            .children(menu)
            .child(
                Button::new(SharedString::from(format!("record-shortcut-{suffix}")))
                    .small()
                    .ghost()
                    .accessibility_label(format!("Edit shortcut for {}: {shown}", item.label))
                    .child(key)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_recording(item, old.clone(), window, cx)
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
        let when = match &recording.old {
            Some(rule) if !keybindings::is_off(rule) => rule.when.clone(),
            _ => item.default_when(),
        };
        let others = recording
            .candidate
            .as_deref()
            .map_or_else(Vec::new, |chord| {
                let bound = keybindings::resolve(keybindings_file::rules(cx));
                key_conditions::clashes(&bound, Some(item), chord, when.as_ref())
            });
        let can_save = candidate.is_some() && problem.is_none();
        v_flex()
            .gap_2()
            .p_4()
            .child(div().text_sm().font_medium().child(item.label))
            .child(
                div()
                    .id("shortcut-recording-control")
                    .key_context(keybindings::KEYS_HELD)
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
            .when(!others.is_empty(), |panel| {
                panel.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().warning)
                        .child(key_conditions::clash_text(&others)),
                )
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
        v_flex()
            .gap_2()
            .p_4()
            .child(div().text_sm().font_medium().child(item.label))
            .child(key_conditions::builder(
                "shortcut-condition",
                &typing.input,
                look,
                cx,
            ))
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

impl SettingsView {
    fn adding_row(
        &self,
        adding: &Adding,
        bound: &[keybindings::Bound],
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let typed = typed_condition(adding.condition.read(cx).value().as_ref());
        let others = match (&adding.chord, adding.item, &typed) {
            (Some(chord), Some(item), Ok(when)) => {
                key_conditions::clashes(bound, Some(item), chord, when.as_ref())
            }
            _ => Vec::new(),
        };
        let shown = match (&adding.chord, adding.recording) {
            (_, true) => "Press shortcut".to_owned(),
            (Some(chord), _) => keybindings::display_chord(chord),
            (None, _) => "Unassigned".to_owned(),
        };
        let can_save = adding.item.is_some() && adding.chord.is_some() && typed.is_ok();
        v_flex()
            .gap_2()
            .p_4()
            .child(div().text_sm().font_medium().child("New keybinding"))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Select::new(&adding.command)
                                .accessibility_label("Command")
                                .placeholder("Command")
                                .search_placeholder("Search"),
                        ),
                    )
                    .child(
                        div()
                            .key_context(keybindings::KEYS_HELD)
                            .track_focus(&self.keyboard.focus)
                            .child(
                                Button::new("new-keybinding-key")
                                    .small()
                                    .outline()
                                    .label(shown.clone())
                                    .accessibility_label(format!("Keybinding: {shown}"))
                                    .disabled(adding.item.is_none())
                                    .when(adding.item.is_none(), |button| {
                                        button.tooltip("Choose a command first")
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let Some(adding) = this.keyboard.adding.as_mut() {
                                            adding.recording = true;
                                            window.focus(&this.keyboard.focus, cx);
                                            cx.notify();
                                        }
                                    })),
                            ),
                    )
                    .when(!others.is_empty(), |row| {
                        row.child(key_conditions::warning(
                            "new-keybinding-clash",
                            key_conditions::clash_text(&others),
                            cx,
                        ))
                    }),
            )
            .when_some(adding.problem.clone(), |panel, problem| {
                panel.child(div().text_sm().text_color(cx.theme().danger).child(problem))
            })
            .child(key_conditions::builder(
                "new-keybinding-when",
                &adding.condition,
                look,
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("save-new-keybinding")
                            .small()
                            .outline()
                            .label("Save")
                            .disabled(!can_save)
                            .on_click(cx.listener(|this, _, _, cx| this.save_added(cx))),
                    )
                    .child(
                        Button::new("cancel-new-keybinding")
                            .small()
                            .ghost()
                            .icon(IconName::X)
                            .accessibility_label("Cancel new keybinding")
                            .tooltip("Cancel new keybinding")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.keyboard.adding = None;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[derive(Clone, Copy)]
enum Choice {
    Record,
    Condition,
    Unassign,
    Remove,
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
            let pending = settings.read(app).keyboard.pending.as_ref().unwrap();
            // Saved anyway, the later rule wins: T3 Code warns and no more.
            assert_eq!(pending.problem, None);
            let item = pending.item;
            let chord = pending.candidate.clone().unwrap();
            let bound = keybindings::resolve(keybindings_file::rules(app));
            let when = item.default_when();
            assert_eq!(
                key_conditions::clashes(&bound, Some(item), &chord, when.as_ref()),
                ["Terminal: Toggle"]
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
            // T3 Code gives a changed row "Remove"; only a default one is unassigned.
            w.click("shortcut-menu-chat.new", app);
        });
        choose(cx, handle, "Remove");
        frame(cx, handle, |w, app| {
            assert_eq!(written(&engine), Some("[]".into()));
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

    #[gpui_kit::test]
    fn saving_the_shown_condition_of_a_send_key_keeps_its_rule(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            workspace::init(app);
        });
        let mut settings = None;
        let handle = cx.open_window(size(px(1110.), px(950.)), |window, app| {
            let view = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            settings = Some(view.clone());
            Root::new(view, window, app)
        });
        let settings = settings.unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            let sends = keybindings::SHORTCUTS.iter().filter(|item| item.sends());
            for item in sends.filter(|item| item.default_chord().is_some()) {
                settings.update(app, |this, cx| {
                    this.edit_condition(*item, None, window, cx);
                    this.persist_keybinding(*item, None, Choice::Condition, window, cx);
                });
                let rules = keybindings::rules_of(*item, keybindings_file::rules(app));
                assert!(!rules.is_empty(), "{}", item.id);
                for rule in rules {
                    assert_eq!(rule.when, item.default_when(), "{}", item.id);
                }
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_keybinding_is_added_with_its_condition_built_by_hand(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            workspace::init(app);
        });
        let mut settings = None;
        let handle = cx.open_window(size(px(1110.), px(950.)), |window, app| {
            let view = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            settings = Some(view.clone());
            Root::new(view, window, app)
        });
        let settings = settings.unwrap();
        let condition = |app: &App| {
            let adding = settings.read(app).keyboard.adding.as_ref().unwrap();
            adding.condition.read(app).value().to_string()
        };
        frame(cx, handle, |w, app| {
            w.click("tab-Keybindings", app);
            w.render_frame(app);
            w.click("add-keybinding", app);
            w.render_frame(app);
        });
        frame(cx, handle, |w, app| {
            // What the picker confirms.
            settings.update(app, |this, cx| {
                let adding = this.keyboard.adding.as_mut().unwrap();
                adding.item = keybindings::item_for("chat.new");
                cx.notify();
            });
            w.render_frame(app);
            w.click("new-keybinding-key", app);
            w.render_frame(app);
            w.press(&primary("j"), app);
        });
        frame(cx, handle, |w, app| {
            // The terminal's key: warned about, and still saved.
            assert!(w.try_find("new-keybinding-clash").is_some());
            w.click("new-keybinding-when-empty-add-condition", app);
            w.render_frame(app);
            assert_eq!(condition(app), "terminalFocus");
            w.click("new-keybinding-when--not", app);
            w.render_frame(app);
            assert_eq!(condition(app), "!terminalFocus");
            w.click("new-keybinding-when-add-group", app);
            w.render_frame(app);
            assert_eq!(
                condition(app),
                "!terminalFocus && (terminalFocus || !terminalFocus)"
            );
            w.click("new-keybinding-when-1-remove", app);
            w.render_frame(app);
            assert_eq!(condition(app), "!terminalFocus");
            w.click("save-new-keybinding", app);
        });
        frame(cx, handle, |w, app| {
            assert!(settings.read(app).keyboard.adding.is_none());
            let added = r#""key":"mod+j","command":"chat.new","when":"!terminalFocus""#;
            let written = written(&engine).unwrap();
            assert!(written.contains(added), "{written}");
            assert!(w.try_find("shortcut-when-chat.new-1").is_some());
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
