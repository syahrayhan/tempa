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
    IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use tempa_core::{Memory, ProjectId, ThreadId};
use tempa_engine::{Engine, SearchHit};

use crate::theme;
use crate::workspace::ToggleSidebar;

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
    MemoryHit {
        text: String,
    },
    /// Opens an external URL (Linear / Jira), then closes the palette.
    Link {
        label: String,
        url: String,
    },
    /// Dispatches the workspace `ToggleSidebar` action (`⌘\`).
    ToggleSidebar,
}

/// `https://linear.app/<workspace>`; `None` when the workspace is blank.
fn linear_url(workspace: &str) -> Option<String> {
    let ws = workspace.trim().trim_matches('/');
    (!ws.is_empty()).then(|| format!("https://linear.app/{ws}"))
}

/// `https://<site>`; a pasted scheme is kept out of the result. `None` when blank.
fn jira_url(site: &str) -> Option<String> {
    let site = site.trim();
    let site = site
        .strip_prefix("https://")
        .or_else(|| site.strip_prefix("http://"))
        .unwrap_or(site)
        .trim_matches('/');
    (!site.is_empty()).then(|| format!("https://{site}"))
}

/// Interactive command palette and FTS5 search view.
pub struct CommandPaletteView {
    engine: Engine,
    /// Memory search stays inside this project when set.
    project_id: Option<ProjectId>,
    query: Entity<InputState>,
    threads: Vec<ThreadSummary>,
    hits: Vec<SearchHit>,
    memory_hits: Vec<Memory>,
    /// Bumped by every search; older answers are dropped.
    search_revision: u64,
    _search_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaletteEvent> for CommandPaletteView {}

impl CommandPaletteView {
    pub fn new(
        engine: Engine,
        project_id: Option<ProjectId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search threads, messages, or commands…")
        });
        query.read(cx).focus_handle(cx).focus(window, cx);

        let sub = cx.subscribe_in(&query, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.run_search(cx);
            }
        });

        let mut this = Self {
            engine,
            project_id,
            query,
            threads: Vec::new(),
            hits: Vec::new(),
            memory_hits: Vec::new(),
            search_revision: 0,
            _search_task: Task::ready(()),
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
        self.search_revision += 1;
        let revision = self.search_revision;
        let text = self.query.read(cx).value().trim().to_string();
        if text.len() < 2 {
            self.hits.clear();
            self.memory_hits.clear();
            self._search_task = Task::ready(());
            cx.notify();
            return;
        }
        let engine = self.engine.clone();
        let project_id = self.project_id.clone();
        self._search_task = cx.spawn(async move |this, cx| {
            let (hits, memories) = cx
                .background_spawn(async move {
                    let hits = engine.search(&text, 12).unwrap_or_default();
                    let memories = engine
                        .search_memories(&text, project_id.as_ref(), 8)
                        .unwrap_or_default();
                    (hits, memories)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.search_revision != revision {
                    return;
                }
                this.hits = hits;
                this.memory_hits = memories;
                cx.notify();
            });
        });
        cx.notify();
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
                label: "Open Project Memory",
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

        if q.is_empty() || "toggle sidebar".contains(&q) {
            items.push(PaletteEntry::ToggleSidebar);
        }

        let settings = self.engine.settings().unwrap_or_default();
        let links = [
            (
                "Linear",
                &settings.linear_workspace,
                linear_url(&settings.linear_workspace),
            ),
            ("Jira", &settings.jira_site, jira_url(&settings.jira_site)),
        ];
        for (name, id, url) in links {
            if let Some(url) = url {
                let label = format!("Open {name} ({})", id.trim());
                if q.is_empty() || label.to_lowercase().contains(&q) {
                    items.push(PaletteEntry::Link { label, url });
                }
            }
        }

        for wf in settings.workflows {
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

        for memory in &self.memory_hits {
            items.push(PaletteEntry::MemoryHit {
                text: memory.text.replace('\n', " "),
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
            // Capture phase: the focused query input would otherwise swallow Escape.
            .capture_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(PaletteEvent::Close);
                }
            }))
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
                                                                Icon::new(IconName::MessageSquare)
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
                                                PaletteEntry::ToggleSidebar => ListItem::new(
                                                    SharedString::from(format!("pal-sidebar-{ix}")),
                                                )
                                                .h(px(34.))
                                                .px_3()
                                                .on_click(cx.listener(|_, _, window, cx| {
                                                    cx.emit(PaletteEvent::Close);
                                                    window.dispatch_action(
                                                        Box::new(ToggleSidebar),
                                                        cx,
                                                    );
                                                }))
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .gap_2()
                                                        .child(
                                                            Icon::new(IconName::PanelLeft).small(),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .text_sm()
                                                                .child("Toggle Sidebar"),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(
                                                                    cx.theme().muted_foreground,
                                                                )
                                                                .child("⌘\\"),
                                                        ),
                                                ),
                                                PaletteEntry::Link { label, url } => ListItem::new(
                                                    SharedString::from(format!("pal-link-{ix}")),
                                                )
                                                .h(px(34.))
                                                .px_3()
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.open_url(&url);
                                                    cx.emit(PaletteEvent::Close);
                                                }))
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .gap_2()
                                                        .child(
                                                            Icon::new(IconName::ExternalLink)
                                                                .small(),
                                                        )
                                                        .child(
                                                            div().flex_1().text_sm().child(label),
                                                        ),
                                                ),
                                                PaletteEntry::MemoryHit { text } => ListItem::new(
                                                    SharedString::from(format!("pal-mem-{ix}")),
                                                )
                                                .h(px(38.))
                                                .px_3()
                                                .on_click(cx.listener(|_, _, _, cx| {
                                                    cx.emit(PaletteEvent::OpenMemory);
                                                }))
                                                .child(
                                                    h_flex()
                                                        .w_full()
                                                        .gap_2()
                                                        .child(
                                                            Icon::new(IconName::Database)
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
                                                                .child(text),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(palette.text_faint)
                                                                .child("memory"),
                                                        ),
                                                ),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_url_formats_and_trims() {
        assert_eq!(
            linear_url("acme").as_deref(),
            Some("https://linear.app/acme")
        );
        assert_eq!(
            linear_url(" /acme/ ").as_deref(),
            Some("https://linear.app/acme")
        );
        assert_eq!(linear_url("  "), None);
    }

    #[test]
    fn jira_url_formats_and_strips_scheme() {
        assert_eq!(
            jira_url("acme.atlassian.net").as_deref(),
            Some("https://acme.atlassian.net")
        );
        assert_eq!(
            jira_url(" http://acme.atlassian.net/ ").as_deref(),
            Some("https://acme.atlassian.net")
        );
        assert_eq!(jira_url(""), None);
    }
}
