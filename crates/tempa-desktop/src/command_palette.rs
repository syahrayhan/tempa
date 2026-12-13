//! Global command palette and search overlay (`Cmd+K` / `Ctrl+K`).
//!
//! Combines quick workspace commands, jumping to any thread across projects,
//! and full-text search over thread messages and memories via [`Engine::search`].

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    list::ListItem,
    v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use tempa_core::ThreadId;
use tempa_engine::{Engine, SearchHit};

use crate::theme;

/// Actions emitted when the user picks an entry in [`CommandPaletteView`].
#[derive(Clone, Debug)]
pub enum PaletteEvent {
    Close,
    OpenThread(ThreadId),
    NewChat,
    OpenFolder,
    ToggleTerminal,
    ToggleFileExplorer,
    OpenReview,
    OpenPrs,
    OpenDevices,
    OpenPreview,
    DelegateSubagent,
    OpenMemory,
    OpenSettings,
    ToggleAppearance,
    OpenOnboarding,
    RunWorkflow(String),
}

#[derive(Clone, Debug)]
struct ThreadSummary {
    id: ThreadId,
    title: String,
    project_name: String,
}

#[derive(Clone, Debug)]
enum PaletteEntry {
    Command {
        label: &'static str,
        shortcut: &'static str,
        icon: IconName,
        event: PaletteEvent,
    },
    Thread(ThreadSummary),
    Workflow {
        id: String,
        name: String,
    },
    SearchHit {
        thread_id: ThreadId,
        snippet: String,
        kind: &'static str,
    },
}

/// Interactive command palette and FTS5 search view.
pub struct CommandPaletteView {
    engine: Engine,
    query: Entity<InputState>,
    threads: Vec<ThreadSummary>,
    hits: Vec<SearchHit>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for CommandPaletteView {}

impl CommandPaletteView {
    pub fn new(engine: Engine, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search threads, messages, or commands…")
        });
        query.read(cx).focus_handle(cx).focus(window, cx);

        let sub = cx.subscribe_in(&query, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.run_search(cx);
                cx.notify();
            }
        });

        let mut this = Self {
            engine,
            query,
            threads: Vec::new(),
            hits: Vec::new(),
            _subscriptions: vec![sub],
        };
        this.reload_threads();
        this
    }

    pub fn reload_threads(&mut self) {
        let mut out = Vec::new();
        if let Ok(projects) = self.engine.projects() {
            for project in projects {
                if let Ok(threads) = self.engine.threads(&project.id) {
                    for thread in threads {
                        out.push(ThreadSummary {
                            id: thread.id,
                            title: thread.title,
                            project_name: project.name.clone(),
                        });
                    }
                }
            }
        }
        self.threads = out;
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let text = self.query.read(cx).value().trim().to_string();
        if text.len() < 2 {
            self.hits.clear();
            return;
        }
        self.hits = self.engine.search(&text, 12).unwrap_or_default();
    }

    fn builtin_commands() -> Vec<PaletteEntry> {
        vec![
            PaletteEntry::Command {
                label: "New chat",
                shortcut: "⌘N",
                icon: IconName::Plus,
                event: PaletteEvent::NewChat,
            },
            PaletteEntry::Command {
                label: "Open project folder…",
                shortcut: "",
                icon: IconName::FolderOpen,
                event: PaletteEvent::OpenFolder,
            },
            PaletteEntry::Command {
                label: "Toggle File Explorer",
                shortcut: "⌘B",
                icon: IconName::Folder,
                event: PaletteEvent::ToggleFileExplorer,
            },
            PaletteEntry::Command {
                label: "Toggle Terminal",
                shortcut: "⌘J",
                icon: IconName::SquareTerminal,
                event: PaletteEvent::ToggleTerminal,
            },
            PaletteEntry::Command {
                label: "Open Diff Review",
                shortcut: "",
                icon: IconName::GitCompare,
                event: PaletteEvent::OpenReview,
            },
            PaletteEntry::Command {
                label: "Open Pull Requests",
                shortcut: "",
                icon: IconName::GitPullRequest,
                event: PaletteEvent::OpenPrs,
            },
            PaletteEntry::Command {
                label: "Open Device Panel (iOS / Android)",
                shortcut: "",
                icon: IconName::Monitor,
                event: PaletteEvent::OpenDevices,
            },
            PaletteEntry::Command {
                label: "Open Rich File Preview",
                shortcut: "",
                icon: IconName::Eye,
                event: PaletteEvent::OpenPreview,
            },
            PaletteEntry::Command {
                label: "Delegate Subagent Thread",
                shortcut: "",
                icon: IconName::Bot,
                event: PaletteEvent::DelegateSubagent,
            },
            PaletteEntry::Command {
                label: "Open Shared Memory",
                shortcut: "",
                icon: IconName::Database,
                event: PaletteEvent::OpenMemory,
            },
            PaletteEntry::Command {
                label: "Open Settings",
                shortcut: "⌘,",
                icon: IconName::Settings,
                event: PaletteEvent::OpenSettings,
            },
            PaletteEntry::Command {
                label: "Run Onboarding Setup Wizard",
                shortcut: "",
                icon: IconName::Rocket,
                event: PaletteEvent::OpenOnboarding,
            },
            PaletteEntry::Command {
                label: "Toggle Light / Dark Mode",
                shortcut: "⌘⇧L",
                icon: IconName::Sun,
                event: PaletteEvent::ToggleAppearance,
            },
        ]
    }

    fn entries(&self, cx: &Context<Self>) -> Vec<PaletteEntry> {
        let q = self.query.read(cx).value().trim().to_lowercase();
        let mut items = Vec::new();

        for cmd in Self::builtin_commands() {
            if let PaletteEntry::Command { label, .. } = &cmd
                && (q.is_empty() || label.to_lowercase().contains(&q))
            {
                items.push(cmd);
            }
        }

        for wf in self.engine.settings().unwrap_or_default().workflows {
            if wf.enabled
                && (q.is_empty() || format!("workflow: {}", wf.name).to_lowercase().contains(&q))
            {
                items.push(PaletteEntry::Workflow {
                    id: wf.id,
                    name: wf.name,
                });
            }
        }

        for thread in &self.threads {
            if q.is_empty()
                || thread.title.to_lowercase().contains(&q)
                || thread.project_name.to_lowercase().contains(&q)
            {
                items.push(PaletteEntry::Thread(thread.clone()));
            }
        }

        for hit in &self.hits {
            let clean = hit.snippet.replace("<mark>", "").replace("</mark>", "");
            items.push(PaletteEntry::SearchHit {
                thread_id: hit.item.thread_id.clone(),
                snippet: clean,
                kind: "message",
            });
        }

        items
    }
}

impl Render for CommandPaletteView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        let entries = self.entries(cx);

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(40.))
                    .flex_none()
                    .px_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("palette-back")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .accessibility_label("Back to chat")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::Close))),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child("Command Palette & Search"),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(px(680.))
                    .mx_auto()
                    .px_5()
                    .py_4()
                    .gap_3()
                    .child(Input::new(&self.query))
                    .child(
                        div()
                            .id("palette-results")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(
                                v_flex()
                                    .rounded(cx.theme().radius_lg)
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .bg(palette.surface)
                                    .children(entries.into_iter().enumerate().map(
                                        |(ix, entry)| {
                                            match entry {
                                                PaletteEntry::Command {
                                                    label,
                                                    shortcut,
                                                    icon,
                                                    event,
                                                } => ListItem::new(SharedString::from(format!(
                                                    "pal-cmd-{ix}"
                                                )))
                                                .h(px(34.))
                                                .px_3()
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.emit(event.clone());
                                                }))
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .gap_2()
                                                        .child(Icon::new(icon).small())
                                                        .child(
                                                            div().flex_1().text_sm().child(label),
                                                        )
                                                        .when(!shortcut.is_empty(), |this| {
                                                            this.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(
                                                                        cx.theme().muted_foreground,
                                                                    )
                                                                    .child(shortcut),
                                                            )
                                                        }),
                                                ),
                                                PaletteEntry::Thread(thread) => {
                                                    let tid = thread.id.clone();
                                                    ListItem::new(SharedString::from(format!(
                                                        "pal-thread-{ix}"
                                                    )))
                                                    .h(px(34.))
                                                    .px_3()
                                                    .on_click(cx.listener(move |_, _, _, cx| {
                                                        cx.emit(PaletteEvent::OpenThread(
                                                            tid.clone(),
                                                        ));
                                                    }))
                                                    .child(
                                                        h_flex()
                                                            .w_full()
                                                            .gap_2()
                                                            .child(
                                                                Icon::new(IconName::Bot)
                                                                    .small()
                                                                    .text_color(
                                                                        cx.theme().muted_foreground,
                                                                    ),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .truncate()
                                                                    .text_sm()
                                                                    .child(thread.title),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(
                                                                        cx.theme().muted_foreground,
                                                                    )
                                                                    .child(thread.project_name),
                                                            ),
                                                    )
                                                }
                                                PaletteEntry::Workflow { id, name } => {
                                                    ListItem::new(SharedString::from(format!(
                                                        "pal-wf-{ix}"
                                                    )))
                                                    .h(px(34.))
                                                    .px_3()
                                                    .on_click(cx.listener(move |_, _, _, cx| {
                                                        cx.emit(PaletteEvent::RunWorkflow(
                                                            id.clone(),
                                                        ));
                                                    }))
                                                    .child(
                                                        h_flex()
                                                            .w_full()
                                                            .gap_2()
                                                            .child(
                                                                Icon::new(IconName::Play).small(),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .truncate()
                                                                    .text_sm()
                                                                    .child(format!(
                                                                        "Workflow: {name}"
                                                                    )),
                                                            ),
                                                    )
                                                }
                                                PaletteEntry::SearchHit {
                                                    thread_id,
                                                    snippet,
                                                    kind,
                                                } => ListItem::new(SharedString::from(format!(
                                                    "pal-hit-{ix}"
                                                )))
                                                .h(px(38.))
                                                .px_3()
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.emit(PaletteEvent::OpenThread(
                                                        thread_id.clone(),
                                                    ));
                                                }))
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .gap_2()
                                                        .child(
                                                            Icon::new(IconName::Search)
                                                                .small()
                                                                .text_color(
                                                                    cx.theme().muted_foreground,
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .truncate()
                                                                .text_xs()
                                                                .child(snippet),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(palette.text_faint)
                                                                .child(kind),
                                                        ),
                                                ),
                                            }
                                        },
                                    )),
                            ),
                    ),
            )
    }
}
