//! Settings → Projects → Actions, as T3 Code has them: the list of all projects
//! or of the picked one, its editor, and the import from `perihelion.json`.

use gpui_kit::component::{
    WindowExt as _,
    input::{Textarea, TextareaState},
};
use gpui_kit::{Focusable as _, Keystroke, WeakEntity};
use perihelion_engine::{ActionIcon, ProjectAction, importable, put_action};

use super::*;
use crate::keybindings_file::{self, Edit};
use crate::workspace::command_rows;
use crate::{keybindings, script_keys};

/// What the picked project's `perihelion.json` lists and leaves out.
type FileActions = Result<(Vec<ProjectAction>, Vec<String>), String>;

#[derive(Default)]
pub(super) struct ProjectActionsPage {
    /// The project whose file is read, while the page shows it.
    of: Option<ProjectId>,
    file: Option<FileActions>,
    _read: Option<Task<()>>,
}

/// A small label after an action's name.
fn badge(look: &Look, text: &'static str) -> AnyElement {
    div()
        .flex_shrink_0()
        .px_1p5()
        .rounded_sm()
        .border_1()
        .border_color(look.border)
        .text_xs()
        .text_color(look.muted)
        .child(text)
        .into_any_element()
}

/// The key that runs `action`, as it shows.
fn key_of(action: &ProjectAction, cx: &App) -> Option<String> {
    let command = action.command_name();
    keybindings::effective(keybindings_file::rules(cx))
        .get(command.as_str())
        .cloned()
        .flatten()
}

/// Gives `command` the key `chord`, or none.
fn bind(engine: &Engine, command: &str, chord: Option<&str>, cx: &mut App) -> Result<(), String> {
    let Some(item) = script_keys::item(command) else {
        return Ok(());
    };
    keybindings_file::load(engine, cx);
    if !keybindings::rules_of(item, keybindings_file::rules(cx)).is_empty() {
        keybindings_file::change(engine, item, Edit::Reset, cx)?;
    }
    match chord {
        Some(chord) => {
            let chord = chord.to_owned();
            keybindings_file::change(engine, item, Edit::Key { old: None, chord }, cx)
        }
        None => Ok(()),
    }
}

impl SettingsView {
    /// Reads the picked project's file when the page is opened.
    // shortcut: a file edited while the page stays open shows when it is opened
    // again; watch it if that is not enough.
    pub(super) fn sync_actions(&mut self, cx: &mut Context<Self>) {
        let of = (self.tab == SettingsTab::Projects)
            .then(|| self.scoped().cloned())
            .flatten();
        let page = &mut self.project_actions;
        if page.of == of {
            return;
        }
        page.of.clone_from(&of);
        page.file = None;
        let engine = self.engine.clone();
        page._read = of.map(|project| {
            cx.spawn(async move |this, cx| {
                let read = cx
                    .background_executor()
                    .spawn(async move {
                        (engine.file_actions(&project)).map_err(|error| error.to_string())
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.project_actions.file = Some(read);
                    cx.notify();
                });
            })
        });
    }

    /// The list the page edits: the picked project's, else that of all.
    fn action_list(&self) -> Vec<ProjectAction> {
        self.scoped_settings()
            .unwrap_or_else(|| self.saved_settings.clone())
            .project_actions
    }

    /// Stores `list` where the page edits; an error says why it was not.
    fn save_actions(
        &mut self,
        list: Vec<ProjectAction>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.set(cx, |s| s.project_actions = list);
        cx.notify();
        match &self.notice {
            Some(notice) => Err(notice.to_string()),
            None => Ok(()),
        }
    }

    fn move_action(&mut self, at: usize, to: usize, cx: &mut Context<Self>) {
        let mut list = self.action_list();
        if at < list.len() && to < list.len() {
            list.swap(at, to);
            let _ = self.save_actions(list, cx);
        }
    }

    /// Removes the action, and its shortcut unless another list has its id.
    fn delete_action(&mut self, id: &str, cx: &mut Context<Self>) {
        let mut list = self.action_list();
        list.retain(|action| action.id != id);
        if self.save_actions(list, cx).is_err() {
            return;
        }
        if (self.engine.action_ids()).is_ok_and(|ids| !ids.iter().any(|other| other == id))
            && let Err(error) = bind(&self.engine, &format!("script.{id}.run"), None, cx)
        {
            self.notice = Some(error.into());
        }
    }

    /// Copies an action of the file, exactly as it was shown.
    fn import_action(&mut self, mut action: ProjectAction, cx: &mut Context<Self>) {
        let mut list = self.action_list();
        let added = self
            .engine
            .new_action_id(&action.name)
            .map_err(|error| error.to_string())
            .and_then(|id| {
                action.id = id;
                put_action(&mut list, action).map_err(str::to_owned)
            })
            .and_then(|()| self.save_actions(list, cx));
        if let Err(error) = added {
            self.notice = Some(error.into());
            cx.notify();
        }
    }

    pub(super) fn projects_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let list = &self.settings.project_actions;
        let project = self.scoped().is_some();
        let mut rows: Vec<AnyElement> = list
            .iter()
            .enumerate()
            .map(|(at, action)| self.action_row(&look, at, list.len(), action, cx))
            .collect();
        let note = |text: SharedString, color: Hsla| {
            div()
                .px_4()
                .py_3()
                .text_sm()
                .text_color(color)
                .child(text)
                .into_any_element()
        };
        if rows.is_empty() {
            rows.push(note("No actions configured.".into(), look.muted));
        }
        let warning = cx.theme().warning;
        let file = self.project_actions.file.as_ref().filter(|_| project);
        match file {
            Some(Ok((_, problems))) => rows.extend(
                (problems.iter()).map(|p| note(format!("perihelion.json: {p}").into(), warning)),
            ),
            Some(Err(error)) => rows.push(note(
                format!("perihelion.json could not be read: {error}").into(),
                warning,
            )),
            None => {}
        }
        let add = Button::new("project-action-add")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label("Add")
            .accessibility_label("Add action")
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_action_dialog(ProjectAction::default(), window, cx);
            }));
        let about = if project {
            "Runs in this checkout or its worktree, with an optional shortcut."
        } else {
            "Runs in each project's checkout or worktree, with an optional shortcut."
        };
        rows.push(setting_row(&look, "Add action", Some(about.into()), add));
        let offered = match file {
            Some(Ok((actions, _))) => importable(actions.clone(), list),
            _ => Vec::new(),
        };
        let import = (!offered.is_empty()).then(|| {
            Button::new("project-action-import")
                .ghost()
                .small()
                .label("Import from perihelion.json")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_import_dialog(offered.clone(), window, cx);
                }))
                .into_any_element()
        });
        let title = if project {
            "Actions"
        } else {
            "Default actions"
        };
        vec![(
            Group::Actions,
            section_with_action(&look, title, import, card(&look, rows)),
        )]
    }

    fn action_row(
        &self,
        look: &Look,
        at: usize,
        count: usize,
        action: &ProjectAction,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = &action.name;
        let step = |id: &str, icon, label: String, to: usize, off: bool, cx: &mut Context<Self>| {
            Button::new(SharedString::from(format!(
                "project-action-{id}-{}",
                action.id
            )))
            .ghost()
            .small()
            .icon(icon)
            .accessibility_label(label.clone())
            .tooltip(label)
            .disabled(off)
            .on_click(cx.listener(move |this, _, _, cx| this.move_action(at, to, cx)))
        };
        let up = step(
            "up",
            IconName::ChevronUp,
            format!("Move {name} up"),
            at.saturating_sub(1),
            at == 0,
            cx,
        );
        let down = step(
            "down",
            IconName::ChevronDown,
            format!("Move {name} down"),
            at + 1,
            at + 1 >= count,
            cx,
        );
        let edited = action.clone();
        let edit = Button::new(SharedString::from(format!(
            "project-action-edit-{}",
            action.id
        )))
        .ghost()
        .small()
        .icon(IconName::Pencil)
        .accessibility_label(format!("Edit {name}"))
        .tooltip(format!("Edit {name}"))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_action_dialog(edited.clone(), window, cx);
        }));
        h_flex()
            .px_4()
            .py_2()
            .gap_3()
            .items_center()
            .child(
                Icon::new(script_keys::icon(action.icon))
                    .small()
                    .text_color(look.muted),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().min_w_0().truncate().text_sm().child(name.clone()))
                            .when(action.run_on_worktree_create, |row| {
                                row.child(badge(look, "setup"))
                            })
                            .when(action.run_on_settle, |row| {
                                row.child(badge(look, "on settle"))
                            })
                            .when(action.preview_url.is_some(), |row| {
                                row.child(badge(look, "preview"))
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .font_family(look.mono.clone())
                            .text_color(look.muted)
                            .child(action.command.clone()),
                    ),
            )
            .children(key_of(action, cx).map(|chord| {
                div()
                    .text_xs()
                    .text_color(look.muted)
                    .child(keybindings::display_chord(&chord))
            }))
            .child(up)
            .child(down)
            .child(edit)
            .into_any_element()
    }

    /// Every character of every action the file lists, to read before importing.
    fn open_import_dialog(
        &mut self,
        offered: Vec<ProjectAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.weak_entity();
        crate::dialogs::form(window, cx, move |form, _, cx| {
            let look = Look::new(cx);
            let items = offered.iter().enumerate().map(|(ix, action)| {
                let name = command_rows(&action.name).join(" ");
                let mut flags: Vec<String> = Vec::new();
                if action.run_on_worktree_create {
                    flags.push("Runs on a new worktree.".into());
                    if !action.run_async {
                        flags.push("The agent waits for it.".into());
                    }
                }
                if action.run_on_settle {
                    flags.push("Runs when a thread settles.".into());
                }
                if action.stop_on_settle {
                    flags.push("Stops when a thread settles.".into());
                }
                if let Some(url) = &action.preview_url {
                    flags.push(format!("Preview URL: {}", command_rows(url).join(" ")));
                    if action.auto_open_preview {
                        flags.push("Opens the preview when it runs.".into());
                    }
                }
                let (view, action) = (view.clone(), action.clone());
                let lines = command_rows(&action.command);
                let import = Button::new(("project-action-take", ix))
                    .outline()
                    .small()
                    .label("Import")
                    .accessibility_label(format!("Import {name}"))
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        let action = action.clone();
                        let _ = view.update(cx, |this, cx| this.import_action(action, cx));
                    });
                v_flex()
                    .gap_1()
                    .py_2()
                    .border_b_1()
                    .border_color(look.border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().text_sm().child(name.clone()))
                            .child(import),
                    )
                    .child(
                        v_flex()
                            .text_xs()
                            .font_family(look.mono.clone())
                            .children(lines.into_iter().map(|line| div().child(line))),
                    )
                    .children(
                        (flags.into_iter())
                            .map(|flag| div().text_xs().text_color(look.muted).child(flag)),
                    )
            });
            form.title("Import from perihelion.json")
                .description("Add actions declared by this checkout without editing them first.")
                .width(px(560.))
                .child(v_flex().children(items))
                .footer(
                    Button::new("project-action-import-close")
                        .outline()
                        .label("Close")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
        });
    }

    /// The editor of `action`; an empty id makes a new one.
    pub(super) fn open_action_dialog(
        &mut self,
        action: ProjectAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        keybindings_file::load(&self.engine, cx);
        let owner = cx.entity().downgrade();
        let engine = self.engine.clone();
        let editor = cx.new(|cx| ActionEditor::new(owner, engine, action, window, cx));
        crate::dialogs::form(window, cx, move |form, _, cx| {
            let editing = !editor.read(cx).draft.id.is_empty();
            let (save, remove) = (editor.clone(), editor.clone());
            form.title(if editing { "Edit Action" } else { "Add Action" })
                .description(
                    "Actions are project-scoped commands you can run from the thread details, the command palette or \
                     keybindings.",
                )
                .width(px(560.))
                .child(editor.clone())
                .footer(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .gap_2()
                        .children(crate::dialogs::form_error(
                            editor.read(cx).error.clone(),
                            cx,
                        ))
                        .when(editing, |footer| {
                            footer.child(
                                Button::new("project-action-delete")
                                    .ghost()
                                    .label("Delete")
                                    .on_click(move |_, window, cx| {
                                        remove.update(cx, |this, cx| {
                                            this.confirm_delete(window, cx);
                                        });
                                    }),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            Button::new("project-action-cancel")
                                .outline()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("project-action-save")
                                .primary()
                                .label(if editing {
                                    "Save changes"
                                } else {
                                    "Save action"
                                })
                                .on_click(move |_, window, cx| {
                                    save.update(cx, |this, cx| this.save(window, cx));
                                }),
                        ),
                )
        });
    }
}

struct ActionEditor {
    owner: WeakEntity<SettingsView>,
    engine: Engine,
    /// The icon and switches; the typed fields are read on save.
    draft: ProjectAction,
    name: Entity<InputState>,
    command: Entity<TextareaState>,
    url: Entity<InputState>,
    /// The chosen key, and the one it had.
    chord: Option<String>,
    had: Option<String>,
    keys: FocusHandle,
    _recording: Subscription,
    error: Option<SharedString>,
}

impl ActionEditor {
    fn new(
        owner: WeakEntity<SettingsView>,
        engine: Engine,
        draft: ProjectAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = |placeholder: &'static str, value: &str, cx: &mut Context<Self>| {
            let value = value.to_owned();
            cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                state.set_value(value, window, cx);
                state
            })
        };
        let name = input("Test", &draft.name, cx);
        let url = input(
            "http://localhost:5173",
            draft.preview_url.as_deref().unwrap_or_default(),
            cx,
        );
        let command = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("bun test");
            state.set_value(draft.command.clone(), window, cx);
            state
        });
        let keys = cx.focus_handle();
        let weak = cx.weak_entity();
        // Before GPUI resolves actions, so a key being recorded does nothing else.
        let recording = cx.intercept_keystrokes({
            let keys = keys.clone();
            move |event, window, app| {
                let key = &event.keystroke;
                // Tab moves the focus and Escape closes the dialog.
                if !keys.is_focused(window)
                    || (key.key == "tab" && !key.modifiers.control)
                    || (key.key == "escape" && !key.modifiers.modified())
                {
                    return;
                }
                let _ = weak.update(app, |this, cx| this.record(key, cx));
                app.stop_propagation();
            }
        });
        let chord = key_of(&draft, cx);
        window.focus(&name.read(cx).focus_handle(cx), cx);
        Self {
            owner,
            engine,
            draft,
            name,
            command,
            url,
            had: chord.clone(),
            chord,
            keys,
            _recording: recording,
            error: None,
        }
    }

    fn record(&mut self, key: &Keystroke, cx: &mut Context<Self>) {
        if ["alt", "control", "function", "platform", "shift"].contains(&key.key.as_str()) {
            return;
        }
        self.error = None;
        if matches!(key.key.as_str(), "backspace" | "delete") && !key.modifiers.modified() {
            self.chord = None;
        } else {
            // A new action has no id yet: any stands in until it is saved.
            let command = match self.draft.id.as_str() {
                "" => "script.new.run".to_owned(),
                _ => self.draft.command_name(),
            };
            let Some(item) = script_keys::item(&command) else {
                return;
            };
            let taken = keybindings::capture(item, key)
                .map_err(str::to_owned)
                .and_then(|chord| {
                    keybindings::validate(item, &chord, keybindings_file::rules(cx), cx)?;
                    Ok(chord)
                });
            match taken {
                Ok(chord) => self.chord = Some(chord),
                Err(error) => self.error = Some(error.into()),
            }
        }
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.store(cx) {
            Ok(()) => window.close_dialog(cx),
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
            }
        }
    }

    fn store(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let mut action = self.draft.clone();
        action.name = self.name.read(cx).value().to_string();
        action.command = self.command.read(cx).value().to_string();
        action.preview_url = Some(self.url.read(cx).value().to_string());
        let mut action = action.checked()?;
        if action.id.is_empty() {
            action.id = (self.engine.new_action_id(&action.name)).map_err(|e| e.to_string())?;
        }
        let command = action.command_name();
        let changed = self.chord != self.had;
        if changed && let (Some(chord), Some(item)) = (&self.chord, script_keys::item(&command)) {
            keybindings::validate(item, chord, keybindings_file::rules(cx), cx)?;
        }
        (self.owner)
            .update(cx, |view, cx| {
                let mut list = view.action_list();
                put_action(&mut list, action)?;
                view.save_actions(list, cx)
            })
            .map_err(|_| "Settings is closed.".to_owned())??;
        if changed {
            bind(&self.engine, &command, self.chord.as_deref(), cx)?;
        }
        Ok(())
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (owner, id) = (self.owner.clone(), self.draft.id.clone());
        let name = self.draft.name.clone();
        window.close_dialog(cx);
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (owner, id) = (owner.clone(), id.clone());
            alert
                .title(format!("Delete action \"{name}\"?"))
                .description("This action cannot be undone.")
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .confirm()
                .on_ok(move |_, _, cx| {
                    let _ = owner.update(cx, |view, cx| view.delete_action(&id, cx));
                    true
                })
        });
    }

    /// A switch with its words beside it.
    fn switch(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        off: bool,
        apply: fn(&mut ProjectAction, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .gap_3()
            .items_center()
            .child(div().flex_1().text_sm().child(label))
            .child(
                Switch::new(id)
                    .accessibility_label(label)
                    .checked(on)
                    .disabled(off)
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        apply(&mut this.draft, *checked);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}

impl Render for ActionEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = Look::new(cx);
        let field = |label: &'static str, control: AnyElement| {
            v_flex()
                .gap_1()
                .child(div().text_sm().font_medium().child(label))
                .child(control)
        };
        let hint = |text: &'static str| div().text_xs().text_color(look.muted).child(text);
        let icons = ActionIcon::ALL.map(|icon| {
            let button = Button::new(SharedString::from(format!(
                "project-action-icon-{}",
                icon.label()
            )))
            .small()
            .icon(script_keys::icon(icon))
            .label(icon.label())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.draft.icon = icon;
                cx.notify();
            }));
            if self.draft.icon == icon {
                button.primary()
            } else {
                button.outline()
            }
        });
        let key = self
            .chord
            .as_deref()
            .map_or_else(|| "Press shortcut".to_owned(), keybindings::display_chord);
        let recorder = div()
            .id("project-action-key")
            .key_context(keybindings::KEYS_HELD)
            .track_focus(&self.keys)
            .tab_index(0)
            .role(gpui_kit::Role::Group)
            .aria_label("Keybinding")
            .on_click(cx.listener(|this, _, window, cx| window.focus(&this.keys, cx)))
            .px_3()
            .py_1p5()
            .border_1()
            .border_color(look.border)
            .rounded(look.radius)
            .text_sm()
            .child(key);
        let url_empty = self.url.read(cx).value().trim().is_empty();
        let draft = &self.draft;
        let (setup, waits, settle, stop, open) = (
            draft.run_on_worktree_create,
            !draft.run_async,
            draft.run_on_settle,
            draft.stop_on_settle,
            draft.auto_open_preview,
        );
        v_flex()
            .gap_4()
            .child(field(
                "Name",
                Input::new(&self.name).aria_label("Name").into_any_element(),
            ))
            .child(field(
                "Icon",
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .children(icons)
                    .into_any_element(),
            ))
            .child(field("Keybinding", recorder.into_any_element()).child(hint(
                "Shortcuts work in every project. Projects using the same action share \
                     its shortcut.",
            )))
            .child(field(
                "Command",
                div()
                    .w_full()
                    .child(Textarea::new(&self.command).aria_label("Command"))
                    .into_any_element(),
            ))
            .child(
                field(
                    "Preview URL (optional)",
                    Input::new(&self.url)
                        .aria_label("Preview URL")
                        .into_any_element(),
                )
                .child(hint(
                    "Open this URL in the in-app preview when this action runs.",
                )),
            )
            .child(self.switch(
                "project-action-setup",
                "Run automatically on worktree creation",
                setup,
                false,
                |action, on| action.run_on_worktree_create = on,
                cx,
            ))
            .child(self.switch(
                "project-action-wait",
                "Wait for it to finish before the agent starts",
                setup && waits,
                !setup,
                |action, on| action.run_async = !on,
                cx,
            ))
            .child(self.switch(
                "project-action-settle",
                "Run in the thread's worktree when the thread settles",
                settle,
                false,
                |action, on| action.run_on_settle = on,
                cx,
            ))
            .child(self.switch(
                "project-action-stop",
                "Stop this action when the thread settles",
                stop,
                false,
                |action, on| action.stop_on_settle = on,
                cx,
            ))
            .child(self.switch(
                "project-action-preview",
                "Open preview automatically when this action runs",
                open && !url_empty,
                url_empty,
                |action, on| action.auto_open_preview = on,
                cx,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_picked_project_imports_adds_and_deletes_its_own_actions(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let file = r#"{"scripts":[{"name":"Lint","command":"cargo clippy","icon":"lint"}]}"#;
        std::fs::write(folder.path().join("perihelion.json"), file).unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap().id;
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(size(px(1200.), px(740.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        let frame: gpui_kit::AnyWindowHandle = window.into();
        let draw = |cx: &mut TestAppContext| {
            for _ in 0..2 {
                cx.run_until_parked();
                cx.update_window(frame, |_, window, app| window.render_frame(app))
                    .unwrap();
            }
        };
        cx.update_window(frame, |_, window, app| {
            view.update(app, |this, cx| {
                this.tab = SettingsTab::Projects;
                this.set_scope(Some(project.clone()), window, cx);
            });
        })
        .unwrap();
        draw(cx);
        // The file is read and offers its action; nothing is the project's yet.
        let offered = cx.read(|app| match &view.read(app).project_actions.file {
            Some(Ok((actions, _))) => actions.clone(),
            other => panic!("{other:?}"),
        });
        assert!(engine.project_actions(&project).unwrap().is_empty());
        cx.update_window(frame, |_, window, app| {
            view.update(app, |this, cx| {
                this.import_action(offered[0].clone(), cx);
                this.open_action_dialog(ProjectAction::default(), window, cx);
            });
        })
        .unwrap();
        draw(cx);
        // The editor saves a second one with a key of its own.
        cx.update_window(frame, |_, window, app| {
            let owner = view.downgrade();
            let engine = engine.clone();
            let editor = app
                .new(|cx| ActionEditor::new(owner, engine, ProjectAction::default(), window, cx));
            editor.update(app, |this, cx| {
                assert_eq!(this.store(cx), Err("Name is required.".to_owned()));
                this.name
                    .update(cx, |input, cx| input.set_value("Dev", window, cx));
                this.command
                    .update(cx, |input, cx| input.set_value("bun dev", window, cx));
                this.chord = Some("mod-shift-y".to_owned());
                this.store(cx).unwrap();
            });
        })
        .unwrap();
        draw(cx);
        let own = engine.project_actions(&project).unwrap();
        let ids: Vec<&str> = own.iter().map(|action| action.id.as_str()).collect();
        assert_eq!(ids, ["lint", "dev"]);
        assert!(engine.settings().unwrap().project_actions.is_empty());
        let keyed = |cx: &mut TestAppContext| cx.read(|app| key_of(&own[1], app));
        assert_eq!(keyed(cx).as_deref(), Some("mod-shift-y"));
        cx.update(|app| {
            view.update(app, |this, cx| this.delete_action("dev", cx));
        });
        draw(cx);
        assert_eq!(engine.project_actions(&project).unwrap().len(), 1);
        assert_eq!(keyed(cx), None);
    }
}
