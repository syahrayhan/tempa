//! The "Scheduled tasks" page and its dialog, laid out like T3 Code's.

use gpui_kit::component::{
    IndexPath, Selectable as _, WindowExt as _,
    input::{Textarea, TextareaState},
    searchable_list::{SearchableListItem, SearchableVec},
    select::{Select, SelectEvent, SelectState},
};
use gpui_kit::{Entity, WeakEntity};
use perihelion_core::{ThreadId, ThreadStatus, TimestampMs, now_ms};
use perihelion_engine::{
    RuntimeMode, Schedule, ScheduledTask, TaskAgent, TaskDelivery, TaskDestination, TaskRun,
    TaskWorkspace, WEEKDAY_NAMES, clock_time, local_now, local_time_text, parse_snooze_until,
    relative_due, time_zone_name,
};

use super::*;

/// The examples an empty page offers: name, badge, prompt, schedule.
fn templates() -> [(&'static str, &'static str, &'static str, Schedule); 3] {
    let daily = |hour, minute, weekdays: &[u8]| Schedule::At {
        hour,
        minute,
        weekdays: weekdays.to_vec(),
    };
    [
        (
            "Nightly dependency check",
            "Daily at 02:00",
            "Update outdated dependencies and open a PR if tests pass.",
            daily(2, 0, &[]),
        ),
        (
            "Triage new issues",
            "Weekdays at 09:30",
            "Label and summarize issues opened since yesterday.",
            daily(9, 30, &[1, 2, 3, 4, 5]),
        ),
        (
            "Watch flaky tests",
            "Every 6 hours",
            "Rerun the flaky suite and report tests that failed twice.",
            Schedule::Every { minutes: 360 },
        ),
    ]
}

const HOW_A_RUN_WORKS: [(&str, &str); 3] = [
    (
        "On schedule",
        "The task starts at its time while Perihelion is open.",
    ),
    (
        "In its workspace",
        "A project checkout or a fresh worktree, with the model you chose.",
    ),
    (
        "As a thread",
        "It lands in the sidebar as a thread, like any other run.",
    ),
];

fn last_thread(task: &ScheduledTask) -> Option<ThreadId> {
    task.runs.iter().find_map(|run| run.thread_id.clone())
}

/// "Weekdays at 09:00 · Next run in 3h".
fn status_line(task: &ScheduledTask, now: TimestampMs) -> String {
    let next = match task.next_run_at {
        _ if !task.enabled => "Paused".to_owned(),
        Some(at) => format!("Next run {}", relative_due(at, now)),
        None => "Not scheduled".to_owned(),
    };
    format!("{} · {next}", task.schedule.label())
}

/// The run the row speaks for. A skip noted while a run is open must not
/// stand for it.
fn shown(task: &ScheduledTask) -> Option<&TaskRun> {
    task.runs
        .iter()
        .find(|run| run.state.is_open())
        .or_else(|| task.runs.first())
}

fn badge(task: &ScheduledTask) -> &'static str {
    shown(task).map_or("Never run", |run| run.state.label())
}

/// Why the task is paused, or why its run failed, was skipped or waits.
fn reason(task: &ScheduledTask) -> Option<String> {
    task.pause_reason
        .clone()
        .or_else(|| shown(task)?.error.clone())
}

impl SettingsView {
    /// Reads the tasks off the UI thread and draws them.
    pub(crate) fn reload_tasks(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        // A newer read replaces one still going.
        self.tasks_load = cx.spawn(async move |this, cx| {
            let tasks = cx
                .background_spawn(async move { engine.scheduled_tasks() })
                .await;
            let _ = this.update(cx, |this, cx| {
                match tasks {
                    Ok(tasks) => this.tasks = Some(tasks),
                    Err(error) => log::warn!("reading the scheduled tasks: {error}"),
                }
                cx.notify();
            });
        });
    }

    pub(super) fn scheduled_tasks_section(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let new_task = Button::new("task-new")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label("New task")
            .on_click(cx.listener(|this, _, window, cx| {
                let task = ScheduledTask {
                    project_id: this.scoped().cloned(),
                    ..ScheduledTask::default()
                };
                this.open_task_dialog(task, window, cx)
            }))
            .into_any_element();
        let muted = look.muted;
        let now = now_ms();
        let mut shown = self.tasks.clone();
        if let (Some(tasks), Some(project)) = (&mut shown, self.scoped()) {
            tasks.retain(|task| task.project_id.as_ref() == Some(project));
        }
        let rows: Vec<AnyElement> = match shown {
            // Not read yet: no examples that a saved task would replace.
            None => Vec::new(),
            Some(tasks) if tasks.is_empty() => self.empty_tasks(look, cx),
            Some(tasks) => tasks
                .into_iter()
                .map(|task| self.task_row(look, task, now, cx))
                .collect(),
        };
        v_flex()
            .gap_2()
            .child(section_with_action(
                look,
                Group::ScheduledTasks.title(),
                Some(new_task),
                card(look, rows),
            ))
            .child(
                div()
                    .px_4()
                    .text_xs()
                    .text_color(muted)
                    .child("Nothing runs while Perihelion is closed."),
            )
            .into_any_element()
    }

    fn empty_tasks(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let muted = look.muted;
        let text = move |title: &'static str, note: &'static str| {
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().text_sm().child(title))
                .child(div().text_xs().text_color(muted).child(note))
        };
        let heading = |title: &'static str| {
            div()
                .px_4()
                .py_2()
                .text_xs()
                .font_medium()
                .text_color(muted)
                .child(title)
                .into_any_element()
        };
        let mut rows = vec![
            div()
                .px_4()
                .py_3()
                .child(text(
                    "No scheduled tasks yet",
                    "A task runs a prompt on a schedule, in a project checkout or a new worktree, \
                     and shows up in the sidebar as a thread when it runs.",
                ))
                .into_any_element(),
            heading("Start from an example"),
        ];
        for (ix, (name, badge, prompt, schedule)) in templates().into_iter().enumerate() {
            rows.push(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_3()
                    .items_center()
                    .child(text(name, prompt))
                    .child(div().text_xs().text_color(muted).child(badge))
                    .child(
                        Button::new(("task-template", ix))
                            .ghost()
                            .small()
                            .label("Use template")
                            .accessibility_label(format!("Use template {name}"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let task = ScheduledTask {
                                    name: name.into(),
                                    prompt: prompt.into(),
                                    schedule: schedule.clone(),
                                    ..ScheduledTask::default()
                                };
                                this.open_task_dialog(task, window, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        rows.push(heading("How a run works"));
        rows.extend(HOW_A_RUN_WORKS.map(|(title, note)| {
            div()
                .px_4()
                .py_2()
                .child(text(title, note))
                .into_any_element()
        }));
        rows
    }

    fn task_row(
        &self,
        look: &Look,
        task: ScheduledTask,
        now: TimestampMs,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = look.muted;
        let danger = cx.theme().danger;
        let id = task.id.clone();
        let error = reason(&task);
        let toggled = task.clone();
        let view = cx.weak_entity();
        let menu_task = task.clone();
        h_flex()
            .px_4()
            .py_3()
            .gap_3()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().text_sm().truncate().child(task.name.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .line_clamp(2)
                            .child(task.prompt.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(status_line(&task, now)),
                    )
                    .when_some(error, |column, error| {
                        column.child(div().text_xs().text_color(danger).child(error))
                    }),
            )
            .child(div().text_xs().text_color(muted).child(badge(&task)))
            .when_some(last_thread(&task), |row, thread| {
                row.child(
                    Button::new(SharedString::from(format!("task-thread-{id}")))
                        .ghost()
                        .small()
                        .label("Open thread")
                        .accessibility_label(format!("Open the last thread of {}", task.name))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(SettingsEvent::OpenThread(thread.clone()));
                        })),
                )
            })
            .child(
                Switch::new(SharedString::from(format!("task-on-{id}")))
                    .accessibility_label(format!("Enable {}", task.name))
                    .checked(task.enabled)
                    .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                        this.switch_task(&toggled, *checked, window, cx);
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("task-menu-{id}")))
                    .ghost()
                    .small()
                    .icon(IconName::Ellipsis)
                    .accessibility_label(format!("Actions for {}", task.name))
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                        let (edit, run, delete) = (view.clone(), view.clone(), view.clone());
                        let (edited, deleted) = (menu_task.clone(), menu_task.clone());
                        let run_id = menu_task.id.clone();
                        menu.item(PopupMenuItem::new("Edit").on_click(move |_, window, cx| {
                            let task = edited.clone();
                            let _ =
                                edit.update(cx, |this, cx| this.open_task_dialog(task, window, cx));
                        }))
                        .item(PopupMenuItem::new("Run now").on_click(move |_, _, cx| {
                            let id = run_id.clone();
                            let _ = run.update(cx, |_, cx| cx.emit(SettingsEvent::RunTask(id)));
                        }))
                        .separator()
                        .item(PopupMenuItem::new("Delete").on_click(move |_, window, cx| {
                            let task = deleted.clone();
                            let _ = delete
                                .update(cx, |this, cx| this.confirm_delete_task(task, window, cx));
                        }))
                    }),
            )
            .into_any_element()
    }

    fn switch_task(
        &mut self,
        task: &ScheduledTask,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Resuming it as it is would run it where nobody chose.
        if enabled && task.needs_project() {
            let task = ScheduledTask {
                enabled: true,
                ..task.clone()
            };
            self.open_task_dialog(task, window, cx);
            return;
        }
        let (engine, id) = (self.engine.clone(), task.id.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    engine.set_scheduled_task_enabled(&id, enabled, &local_now())
                })
                .await;
            let _ = this.update(cx, |this, cx| this.task_result(result.map(|_| ()), cx));
        })
        .detach();
    }

    fn task_result(&mut self, result: perihelion_engine::Result<()>, cx: &mut Context<Self>) {
        if let Err(error) = result {
            self.status = Some(format!("Could not update scheduled task: {error}").into());
        }
        self.reload_tasks(cx);
        cx.notify();
    }

    fn confirm_delete_task(
        &mut self,
        task: ScheduledTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.weak_entity();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (view, id) = (view.clone(), task.id.clone());
            alert
                .title(format!("Delete \"{}\"?", task.name))
                .description("This cannot be undone.")
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .confirm()
                .on_ok(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let result = this.engine.delete_scheduled_task(&id);
                        this.task_result(result, cx);
                    });
                    true
                })
        });
    }

    /// The dialog for `task`; an empty id makes a new one.
    pub(super) fn open_task_dialog(
        &mut self,
        task: ScheduledTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = if task.id.is_empty() {
            "New scheduled task"
        } else {
            "Edit scheduled task"
        };
        let owner = cx.entity().downgrade();
        let (engine, agents) = (self.engine.clone(), self.agents.clone());
        let project = self.current_project.clone();
        let editor = cx.new(|cx| TaskEditor::new(owner, engine, agents, task, project, window, cx));
        crate::dialogs::form(window, cx, move |form, window, cx| {
            let room = window.viewport_size().height - px(48.);
            let save = editor.clone();
            let save_label = if editor.read(cx).draft.id.is_empty() {
                "Create task"
            } else {
                "Save task"
            };
            form.title(title)
                .description(
                    "Run a prompt automatically on an interval, at a fixed time, or once at a set \
                     date.",
                )
                .width(px(672.))
                .child(
                    v_flex()
                        .id("task-dialog")
                        .max_h(room - px(240.))
                        .overflow_y_scroll()
                        .child(editor.clone()),
                )
                .footer(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("task-cancel")
                                .outline()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("task-save")
                                .primary()
                                .label(save_label)
                                .on_click(move |_, window, cx| {
                                    save.update(cx, |this, cx| this.save(window, cx));
                                }),
                        ),
                )
        });
    }
}

/// A chat the task can keep writing to.
#[derive(Clone)]
struct ThreadChoice {
    id: ThreadId,
    title: SharedString,
}

impl SearchableListItem for ThreadChoice {
    type Value = ThreadId;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    At,
    Once,
    Every,
}

struct TaskEditor {
    owner: WeakEntity<SettingsView>,
    engine: Engine,
    /// What the pickers have chosen; typed fields are read on save.
    draft: ScheduledTask,
    mode: Mode,
    weekdays: Vec<u8>,
    projects: Vec<Project>,
    agents: Vec<AgentChoice>,
    threads: Vec<(Option<ProjectId>, ThreadChoice)>,
    name: Entity<InputState>,
    prompt: Entity<TextareaState>,
    time: Entity<InputState>,
    run_on: Entity<InputState>,
    every: Entity<InputState>,
    checkout: Entity<InputState>,
    thread: Entity<SelectState<SearchableVec<ThreadChoice>>>,
    _thread_picked: Subscription,
    saving: bool,
    error: Option<SharedString>,
}

fn input(
    window: &mut Window,
    cx: &mut Context<TaskEditor>,
    placeholder: &'static str,
    value: String,
) -> Entity<InputState> {
    cx.new(|cx| {
        let mut state = InputState::new(window, cx).placeholder(placeholder);
        if !value.is_empty() {
            state.set_value(value, window, cx);
        }
        state
    })
}

impl TaskEditor {
    fn new(
        owner: WeakEntity<SettingsView>,
        engine: Engine,
        agents: Vec<AgentChoice>,
        mut draft: ScheduledTask,
        current_project: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let projects = engine.projects().unwrap_or_default();
        if draft.id.is_empty() {
            draft.project_id = current_project.filter(|id| projects.iter().any(|p| &p.id == id));
            if let Some(id) = &draft.project_id {
                draft.runtime_mode = engine.default_runtime_mode(id);
            }
        }
        let mut threads = Vec::new();
        for project in &projects {
            for thread in engine.threads(&project.id).unwrap_or_default() {
                if thread.status != ThreadStatus::Archived {
                    let title = format!("{} — {}", thread.title, project.name).into();
                    let choice = ThreadChoice {
                        id: thread.id,
                        title,
                    };
                    threads.push((Some(project.id.clone()), choice));
                }
            }
        }
        let (mode, weekdays, time, run_on, every) = match &draft.schedule {
            Schedule::At {
                hour,
                minute,
                weekdays,
            } => (
                Mode::At,
                weekdays.clone(),
                format!("{hour:02}:{minute:02}"),
                String::new(),
                15,
            ),
            Schedule::Once { at } => (
                Mode::Once,
                vec![1, 2, 3, 4, 5],
                "09:00".to_owned(),
                local_time_text(*at),
                15,
            ),
            Schedule::Every { minutes } => (
                Mode::Every,
                vec![1, 2, 3, 4, 5],
                "09:00".to_owned(),
                String::new(),
                *minutes,
            ),
        };
        let checkout = match &draft.workspace {
            TaskWorkspace::Checkout { path } => path.clone(),
            _ => String::new(),
        };
        let listed: Vec<ThreadChoice> = threads.iter().map(|(_, t)| t.clone()).collect();
        let picked = listed
            .iter()
            .position(|t| Some(&t.id) == draft.thread_id.as_ref())
            .map(|row| IndexPath::default().row(row));
        let thread = cx.new(|cx| {
            SelectState::new(SearchableVec::new(listed), picked, window, cx).searchable(true)
        });
        let thread_picked = cx.subscribe(
            &thread,
            |this, _, event: &SelectEvent<SearchableVec<ThreadChoice>>, cx| {
                if let SelectEvent::Confirm(Some(id)) = event {
                    this.pick_thread(id.clone());
                    cx.notify();
                }
            },
        );
        let name = input(
            window,
            cx,
            "e.g. Check for Sentry issues",
            draft.name.clone(),
        );
        let prompt = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("What should the agent do each time this runs?");
            state.set_value(draft.prompt.clone(), window, cx);
            state
        });
        Self {
            owner,
            engine,
            mode,
            weekdays,
            projects,
            agents,
            threads,
            name,
            prompt,
            time: input(window, cx, "09:00", time),
            run_on: input(window, cx, "2026-12-31 09:00", run_on),
            every: input(window, cx, "15", every.to_string()),
            checkout: input(window, cx, "/path/to/checkout", checkout),
            thread,
            _thread_picked: thread_picked,
            // Why it was paused, when the dialog opens to put that right.
            error: draft
                .needs_project()
                .then(|| draft.pause_reason.clone())
                .flatten()
                .map(Into::into),
            saving: false,
            draft,
        }
    }

    /// Binding a chat takes its project and its permission mode.
    fn pick_thread(&mut self, id: ThreadId) {
        if let Some((project, _)) = self.threads.iter().find(|(_, t)| t.id == id) {
            // A chat outside every listed project keeps the task's.
            self.draft.project_id = project.clone();
        }
        self.draft.runtime_mode = self.engine.chat_runtime_mode(&id);
        self.draft.thread_id = Some(id);
    }

    fn task(&self, cx: &App) -> std::result::Result<ScheduledTask, &'static str> {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let mut task = self.draft.clone();
        task.name = text(&self.name);
        task.prompt = self.prompt.read(cx).value().trim().to_owned();
        task.schedule = match self.mode {
            Mode::At => {
                let (hour, minute) =
                    clock_time(&text(&self.time)).ok_or("Enter the time as HH:MM.")?;
                Schedule::At {
                    hour: hour as u8,
                    minute: minute as u8,
                    weekdays: self.weekdays.clone(),
                }
            }
            Mode::Every => Schedule::Every {
                minutes: text(&self.every)
                    .parse()
                    .ok()
                    .filter(|minutes| *minutes >= 1)
                    .ok_or("Enter an interval of at least one minute.")?,
            },
            Mode::Once => {
                let typed = text(&self.run_on);
                let at = match self.draft.schedule {
                    // Unchanged, it keeps its instant, even a past one.
                    Schedule::Once { at } if local_time_text(at) == typed => at,
                    _ => parse_snooze_until(&typed, now_ms())
                        .ok_or("Enter a future date and time as YYYY-MM-DD HH:MM.")?,
                };
                Schedule::Once { at }
            }
        };
        if task.destination == TaskDestination::NewThread {
            task.thread_id = None;
            if matches!(task.workspace, TaskWorkspace::Checkout { .. }) {
                let path = text(&self.checkout);
                if path.is_empty() {
                    return Err("Enter the path of the checkout to run in.");
                }
                task.workspace = TaskWorkspace::Checkout { path };
            }
        } else if task.thread_id.is_none() && task.id.is_empty() {
            // It makes its chat on the first run, unless one was chosen.
            task.workspace = TaskWorkspace::Project;
        }
        Ok(task)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A second click must not make a second task.
        if self.saving {
            return;
        }
        let task = match self.task(cx) {
            Ok(task) => task,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return;
            }
        };
        self.saving = true;
        let (engine, owner) = (self.engine.clone(), self.owner.clone());
        cx.spawn_in(window, async move |this, cx| {
            // Saving looks at the task's folder, which may be slow to answer.
            let saved = cx
                .background_spawn(async move { engine.save_scheduled_task(task, &local_now()) })
                .await;
            if saved.is_ok() {
                let _ = owner.update(cx, |owner, cx| owner.reload_tasks(cx));
            }
            // The editor is gone when the dialog was closed meanwhile.
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match saved {
                    Ok(_) => window.close_dialog(cx),
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A labelled drop-down that writes its pick with `apply`.
    fn choose<T: Clone + PartialEq + 'static>(
        &self,
        id: &'static str,
        label: &'static str,
        options: Vec<(SharedString, T)>,
        current: T,
        apply: fn(&mut Self, T),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shown = options
            .iter()
            .find(|(_, value)| *value == current)
            .map(|(name, _)| name.clone())
            .unwrap_or_else(|| "Unavailable".into());
        let view = cx.weak_entity();
        let button = Button::new(id)
            .outline()
            .small()
            .dropdown_caret(true)
            .label(shown.clone())
            .accessibility_label(format!("{label}: {shown}"))
            .dropdown_menu(move |menu, _, _| {
                options.iter().fold(
                    menu.scrollable(true).max_h(px(320.)),
                    |menu, (name, value)| {
                        let (view, value) = (view.clone(), value.clone());
                        menu.item(
                            PopupMenuItem::new(name.clone())
                                .checked(value == current)
                                .on_click(move |_, _, cx| {
                                    let value = value.clone();
                                    let _ = view.update(cx, |this, cx| {
                                        apply(this, value);
                                        cx.notify();
                                    });
                                }),
                        )
                    },
                )
            });
        field(label, button.into_any_element(), cx)
    }

    fn switch(
        &self,
        id: &'static str,
        title: &'static str,
        note: &'static str,
        on: bool,
        apply: fn(&mut Self, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .gap_3()
            .items_center()
            .child(
                v_flex().flex_1().child(div().text_sm().child(title)).child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(note),
                ),
            )
            .child(
                Switch::new(id)
                    .accessibility_label(title)
                    .checked(on)
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        apply(this, *checked);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn toggle_button(
        &self,
        id: impl Into<gpui_kit::ElementId>,
        label: &'static str,
        on: bool,
        click: impl Fn(&mut Self) + 'static,
        cx: &mut Context<Self>,
    ) -> Button {
        let button = Button::new(id)
            .small()
            .label(label)
            .selected(on)
            .on_click(cx.listener(move |this, _, _, cx| {
                click(this);
                cx.notify();
            }));
        if on {
            button.primary()
        } else {
            button.outline()
        }
    }

    fn render_schedule(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut modes = h_flex().gap_1();
        for (mode, label) in [
            (Mode::At, "At a time"),
            (Mode::Once, "Once"),
            (Mode::Every, "Every interval"),
        ] {
            modes = modes.child(self.toggle_button(
                label,
                label,
                self.mode == mode,
                move |this| this.mode = mode,
                cx,
            ));
        }
        let body = match self.mode {
            Mode::Once => field(
                "Run on",
                Input::new(&self.run_on)
                    .aria_label("Run on")
                    .into_any_element(),
                cx,
            ),
            Mode::Every => h_flex()
                .gap_2()
                .items_center()
                .child(div().text_sm().child("Run every"))
                .child(
                    div()
                        .w(px(80.))
                        .child(Input::new(&self.every).aria_label("Interval in minutes")),
                )
                .child(div().text_sm().child("minute(s)"))
                .into_any_element(),
            Mode::At => {
                let mut days = h_flex().gap_1().flex_wrap();
                // Monday first, as T3 orders them.
                for day in [1u8, 2, 3, 4, 5, 6, 0] {
                    let label = &WEEKDAY_NAMES[usize::from(day)][..2];
                    days = days.child(self.toggle_button(
                        ("task-day", usize::from(day)),
                        label,
                        self.weekdays.contains(&day),
                        move |this| {
                            if let Some(at) = this.weekdays.iter().position(|d| *d == day) {
                                this.weekdays.remove(at);
                            } else {
                                this.weekdays.push(day);
                            }
                        },
                        cx,
                    ));
                }
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().text_sm().child("Run at"))
                            .child(
                                div()
                                    .w(px(80.))
                                    .child(Input::new(&self.time).aria_label("Run at")),
                            )
                            .child(div().text_xs().text_color(muted).child(time_zone_name()))
                            .child(div().text_sm().child("on")),
                    )
                    .child(days)
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("No day chosen means every day."),
                    )
                    .into_any_element()
            }
        };
        v_flex()
            .gap_2()
            .child(div().text_xs().text_color(muted).child("Schedule"))
            .child(modes)
            .child(body)
            .into_any_element()
    }

    /// The agents a run can use in the task's project.
    fn offered_agents(&self) -> Vec<AgentChoice> {
        let agents = self.agents.clone();
        let Some(project) = &self.draft.project_id else {
            return agents.into_iter().filter(|a| a.available).collect();
        };
        let off = self.engine.providers_off(project).unwrap_or_default();
        (self.engine.agents_for(project, agents).into_iter())
            .filter(|a| a.available && !off.contains(&a.provider))
            .collect()
    }

    fn render_agent(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let scope = self.draft.agent.as_ref().map(|agent| agent.scope.clone());
        let mut agents: Vec<(SharedString, Option<String>)> =
            vec![("Project default".into(), None)];
        for agent in self.offered_agents().iter() {
            agents.push((agent.label.clone().into(), Some(agent.provider_scope())));
        }
        let mut fields = vec![self.choose(
            "task-agent",
            "Agent",
            agents,
            scope.clone(),
            |this, scope| {
                this.draft.agent = scope.map(|scope| TaskAgent { scope, model: None });
            },
            cx,
        )];
        let chosen = self
            .agents
            .iter()
            .find(|agent| Some(agent.provider_scope()) == scope);
        if let Some(agent) = chosen {
            let mut models: Vec<(SharedString, Option<String>)> =
                vec![("Default model".into(), None)];
            for model in &agent.models {
                if model.id != "default" {
                    models.push((model.label.clone().into(), Some(model.id.clone())));
                }
            }
            fields.push(self.choose(
                "task-model",
                "Model",
                models,
                self.draft.agent.as_ref().and_then(|a| a.model.clone()),
                |this, model| {
                    if let Some(agent) = &mut this.draft.agent {
                        agent.model = model;
                    }
                },
                cx,
            ));
        }
        fields
    }
}

/// A small label over its control.
fn field(label: &'static str, control: AnyElement, cx: &App) -> AnyElement {
    v_flex()
        .gap_1()
        .items_start()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(control)
        .into_any_element()
}

impl Render for TaskEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bound = self.draft.destination != TaskDestination::NewThread;
        let destination = self.choose(
            "task-destination",
            "Destination",
            vec![
                ("New thread each run".into(), TaskDestination::NewThread),
                (
                    "One thread, continuing the conversation".into(),
                    TaskDestination::Continue,
                ),
                (
                    "One thread, fresh session each run".into(),
                    TaskDestination::FreshSession,
                ),
            ],
            self.draft.destination,
            |this, value| {
                this.draft.destination = value;
                if value == TaskDestination::NewThread {
                    this.draft.thread_id = None;
                }
            },
            cx,
        );
        let mut projects: Vec<(SharedString, Option<ProjectId>)> =
            vec![("No project".into(), None)];
        projects.extend(
            self.projects
                .iter()
                .map(|p| (p.name.clone().into(), Some(p.id.clone()))),
        );
        let mut pickers = h_flex().gap_3().flex_wrap().items_start();
        // A bound chat already has its project and its model.
        if self.draft.thread_id.is_none() {
            pickers = pickers.child(self.choose(
                "task-project",
                "Project",
                projects,
                self.draft.project_id.clone(),
                |this, project| {
                    if let Some(id) = &project {
                        this.draft.runtime_mode = this.engine.default_runtime_mode(id);
                    }
                    this.draft.project_id = project;
                },
                cx,
            ));
            if !bound && self.draft.project_id.is_some() {
                let checkout = match &self.draft.workspace {
                    TaskWorkspace::Checkout { path } => path.clone(),
                    _ => String::new(),
                };
                pickers = pickers.child(self.choose(
                    "task-workspace",
                    "Workspace",
                    vec![
                        ("Create a new worktree".into(), TaskWorkspace::Worktree),
                        ("Use the project checkout".into(), TaskWorkspace::Project),
                        (
                            "Use a specific checkout".into(),
                            TaskWorkspace::Checkout {
                                path: checkout.clone(),
                            },
                        ),
                    ],
                    self.draft.workspace.clone(),
                    |this, workspace| this.draft.workspace = workspace,
                    cx,
                ));
            }
            pickers = pickers.children(self.render_agent(cx));
        }
        pickers = pickers.child(
            self.choose(
                "task-permission",
                "Permissions",
                RuntimeMode::ALL
                    .iter()
                    .map(|mode| (mode.label().into(), *mode))
                    .collect(),
                self.draft.runtime_mode,
                |this, mode| this.draft.runtime_mode = mode,
                cx,
            ),
        );
        let checkout_path = !bound
            && self.draft.project_id.is_some()
            && matches!(self.draft.workspace, TaskWorkspace::Checkout { .. });
        v_flex()
            .gap_4()
            .child(field(
                "Name",
                div()
                    .w_full()
                    .child(Input::new(&self.name).aria_label("Name"))
                    .into_any_element(),
                cx,
            ))
            .child(destination)
            .when(bound, |form| {
                form.child(field(
                    "Thread",
                    div()
                        .w_full()
                        .child(
                            Select::new(&self.thread)
                                .accessibility_label("Thread")
                                .placeholder("A new thread on the first run")
                                .search_placeholder("Search all threads..."),
                        )
                        .into_any_element(),
                    cx,
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Deleting the thread pauses the task."),
                )
            })
            .when(self.draft.destination == TaskDestination::Continue, |form| {
                form.child(self.choose(
                    "task-delivery",
                    "Delivery",
                    vec![
                        ("Queue".into(), TaskDelivery::Queue),
                        ("Steer".into(), TaskDelivery::Steer),
                    ],
                    self.draft.delivery,
                    |this, delivery| this.draft.delivery = delivery,
                    cx,
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("A run waits for a busy thread. Steer waits too: agents here can't take input in the middle of a turn."),
                )
            })
            .child(pickers)
            .when(checkout_path, |form| {
                form.child(field(
                    "Checkout path",
                    div()
                        .w_full()
                        .child(Input::new(&self.checkout).aria_label("Checkout path"))
                        .into_any_element(),
                    cx,
                ))
            })
            .child(field(
                "Prompt",
                div()
                    .w_full()
                    .child(Textarea::new(&self.prompt).aria_label("Prompt"))
                    .into_any_element(),
                cx,
            ))
            .child(self.render_schedule(cx))
            .child(self.switch(
                "task-quiet",
                "Settle quiet runs",
                "A successful run with no reply settles its thread without an alert.",
                self.draft.settle_quiet,
                |this, on| this.draft.settle_quiet = on,
                cx,
            ))
            .child(self.switch(
                "task-enabled",
                "Enabled",
                "Disabled tasks stay saved but do not run.",
                self.draft.enabled,
                |this, on| this.draft.enabled = on,
                cx,
            ))
            .when_some(self.error.clone(), |form, error| {
                form.child(div().text_sm().text_color(cx.theme().danger).child(error))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::Root;
    use gpui_kit::{AppContext as _, TestAppContext, size, test::TestWindowExt as _};
    use perihelion_engine::RunState;

    #[test]
    fn a_row_says_its_schedule_state_and_last_result() {
        let mut task = ScheduledTask {
            next_run_at: Some(3 * 3_600_000),
            ..ScheduledTask::default()
        };
        assert_eq!(status_line(&task, 0), "Weekdays at 09:00 · Next run in 3h");
        assert_eq!(badge(&task), "Never run");
        task.enabled = false;
        assert_eq!(status_line(&task, 0), "Weekdays at 09:00 · Paused");
    }

    #[gpui_kit::test]
    fn a_template_opens_a_filled_dialog_that_checks_and_saves(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(size(px(1000.), px(1400.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                this.tab = SettingsTab::ScheduledTasks;
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let window: gpui_kit::AnyWindowHandle = window.into();
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&|window, app| window.click(("task-template", 1usize), app));
        step(&|window, app| window.click("task-save", app));
        let saved = engine.scheduled_tasks().unwrap().remove(0);
        assert_eq!(saved.name, "Triage new issues");
        assert_eq!(saved.schedule.label(), "Weekdays at 09:30");
        assert!(saved.enabled && saved.next_run_at.is_some());
        assert_eq!(saved.runtime_mode, RuntimeMode::ApprovalRequired);
        // The row of the saved task is drawn.
        step(&|window, _| {
            assert!(
                window
                    .find(SharedString::from(format!("task-menu-{}", saved.id)))
                    .visible()
            )
        });
    }

    #[gpui_kit::test]
    fn resuming_a_moved_schedule_without_a_project_asks_for_one(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        engine
            .update_settings(|s| {
                s.workflows = vec![perihelion_engine::WorkflowConfig {
                    id: "old".into(),
                    name: "Old".into(),
                    trigger: String::new(),
                    prompt: "Do it.".into(),
                    enabled: true,
                    schedule: Some(perihelion_engine::WorkflowSchedule::Daily {
                        hour: 9,
                        minute: 0,
                        weekdays_only: false,
                    }),
                    project_id: None,
                }];
            })
            .unwrap();
        engine
            .store()
            .delete_setting("workflow_schedules_moved")
            .unwrap();
        // Opening moves the schedule to a task.
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let window = cx.open_window(size(px(1000.), px(1400.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                this.tab = SettingsTab::ScheduledTasks;
                this
            });
            Root::new(entity, window, app)
        });
        let window: gpui_kit::AnyWindowHandle = window.into();
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(&|window, app| window.click("task-on-workflow-old", app));
        let task = engine.scheduled_task("workflow-old").unwrap().unwrap();
        assert!(!task.enabled && task.needs_project());
        // The dialog is open instead, and saving it resumes the task.
        step(&|window, app| window.click("task-save", app));
        let task = engine.scheduled_task("workflow-old").unwrap().unwrap();
        assert!(task.enabled && task.pause_reason.is_none());
    }

    #[test]
    fn a_row_says_why_its_time_was_skipped() {
        let skipped = TaskRun {
            id: "run".into(),
            started_at: 0,
            state: RunState::Skipped,
            manual: false,
            thread_id: None,
            error: Some("Skipped: five scheduled runs were already open.".into()),
            sent_at: None,
            owner: None,
            turn: None,
            slot: None,
            date: None,
        };
        let task = ScheduledTask {
            runs: vec![skipped.clone()],
            ..ScheduledTask::default()
        };
        assert_eq!(reason(&task), skipped.error);
    }
}
