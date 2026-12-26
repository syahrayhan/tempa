//! Rows of the thread details card that came after the first ones: the
//! project's repositories, the servers the chat's processes run and the chats
//! it comes from and started. The card's list of rows is here too, for Settings.

use std::time::Duration;

use perihelion_acp::processes::stop_process;
use perihelion_engine::Server;

use super::render::details_card::row;
use super::*;
use crate::workspace::header::icon_button;

/// What the card can show, by the id kept in settings.
pub(crate) const ITEMS: [(&str, &str); 13] = [
    ("workspace", "Local checkout or worktree"),
    ("open-in", "Open in editor"),
    ("scripts", "Project scripts"),
    ("branch", "Branch and pull request"),
    ("linked", "Linked items"),
    ("git", "Git actions"),
    ("repositories", "Repositories"),
    ("changes", "Changes"),
    ("servers", "Servers"),
    ("lineage", "Lineage"),
    ("usage", "Usage limits"),
    ("context", "Context window"),
    ("cost", "Cost"),
];

/// Server rows shown before "Show more", and how many each press adds.
const SERVER_PAGE: usize = 4;
/// Lineage rows shown before "Show more", and how many each press adds.
const LINEAGE_FIRST: usize = 6;
const LINEAGE_MORE: usize = 12;
/// How often the card looks for servers while it is on screen.
const SERVER_WATCH: Duration = Duration::from_secs(3);

/// The servers last found, and how far the card's lists are unfolded.
#[derive(Default)]
pub(super) struct DetailsRows {
    servers: (Option<ThreadId>, Vec<Server>),
    more_servers: usize,
    more_lineage: usize,
}

impl Workspace {
    /// The card as it starts: every row but Git actions.
    pub(super) fn reset_details(&mut self, cx: &mut Context<Self>) {
        self.edit_settings(|settings| settings.hidden_details.clear(), cx);
        self.show_git_actions(false, cx);
    }

    /// Looks for the open chat's servers for as long as the window lives.
    pub(super) fn watch_servers(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SERVER_WATCH).await;
                if this.update(cx, |this, cx| this.sample_servers(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Reads the servers off the UI thread, if the card would show them.
    pub(super) fn sample_servers(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        if !self.details_shown() || !self.details_item("servers") {
            return;
        }
        let thread = open.thread.id.clone();
        let mut agents: Vec<u32> = self
            .live
            .values()
            .filter(|live| live.thread_id == thread)
            .map(|live| live.connection.pid())
            .collect();
        agents.extend(self.side_chats.get(&thread).and_then(|side| side.pid()));
        let terminals: Vec<u32> = self
            .terminals
            .get(&open.workdir)
            .into_iter()
            .flatten()
            .filter_map(|view| view.read(cx).process_id())
            .collect();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    perihelion_engine::listening_servers(&agents, &terminals)
                })
                .await;
            // A system that cannot say shows no servers.
            let found = found.unwrap_or_default();
            let _ = this.update(cx, |this, cx| this.show_servers(thread, found, cx));
        })
        .detach();
    }

    fn show_servers(&mut self, thread: ThreadId, found: Vec<Server>, cx: &mut Context<Self>) {
        let next = (Some(thread), found);
        if self.details_rows.servers != next {
            self.details_rows.servers = next;
            cx.notify();
        }
    }

    fn stop_server(&mut self, pid: u32, started: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let stopped = cx
                .background_spawn(async move { stop_process(pid, &started) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = stopped {
                    this.fail("Couldn't stop the server", error);
                }
                this.sample_servers(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn server_rows(&self, open: &OpenThread, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (of, servers) = &self.details_rows.servers;
        if of.as_ref() != Some(&open.thread.id) {
            return Vec::new();
        }
        let shown = SERVER_PAGE + self.details_rows.more_servers;
        let mut rows: Vec<AnyElement> = servers
            .iter()
            .take(shown)
            .map(|server| {
                let (port, pid, started) = (server.port, server.pid, server.started.clone());
                let url = format!("http://localhost:{port}");
                let label = format!("{} :{port}", server.name);
                let (stop_name, stop_hint) = stop_words(server);
                h_flex()
                    .w_full()
                    .child(
                        row(
                            SharedString::from(format!("server-{port}-{pid}")),
                            IconName::Globe,
                            &label,
                            cx,
                        )
                        .flex_1()
                        .tooltip(format!("Open {url}"))
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.open_link(&url, false, window, cx),
                        )),
                    )
                    .child(
                        icon_button(
                            SharedString::from(format!("stop-server-{port}-{pid}")),
                            IconName::CircleStop,
                        )
                        .size(px(32.))
                        .text_color(cx.theme().muted_foreground)
                        .accessibility_label(stop_name)
                        .tooltip(stop_hint)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.stop_server(pid, started.clone(), cx)
                        })),
                    )
                    .into_any_element()
            })
            .collect();
        let hidden = servers.len().saturating_sub(shown);
        if hidden > 0 {
            let label = format!("Show {} more", hidden.min(SERVER_PAGE));
            rows.push(
                row("servers-more", IconName::ChevronDown, &label, cx)
                    .w_full()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.details_rows.more_servers += SERVER_PAGE;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        rows
    }

    /// The project's repositories the chat works in, if there is more than one.
    pub(super) fn repository_rows(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let linked = open.linked_repos.included();
        if linked.is_empty() {
            return Vec::new();
        }
        let main = (open.project.name.clone(), open.project.root_path.clone());
        std::iter::once(main)
            .chain(linked)
            .enumerate()
            .map(|(ix, (name, root))| {
                let folder = PathBuf::from(&root);
                let changed = open.repo_changes.iter().flatten();
                let stat = changed
                    // Only the project's own name can be a linked repository's too.
                    .filter(|repo| repo.name == name && (repo.root == open.workdir) == (ix == 0))
                    .flat_map(|repo| &repo.changes)
                    .fold(None, |sum, change| {
                        let (a, d) = sum.unwrap_or((0, 0));
                        Some((
                            a + u64::from(change.additions),
                            d + u64::from(change.deletions),
                        ))
                    });
                row(
                    SharedString::from(format!("repository-{ix}")),
                    IconName::FolderGit2,
                    &name,
                    cx,
                )
                .children(stat.map(|(a, d)| crate::change_tree::diff_stat(a, d, cx)))
                .w_full()
                .tooltip(format!("{root}\n{REVEAL_LABEL}"))
                .on_click(move |_, _, cx| cx.reveal_path(&folder))
                .into_any_element()
            })
            .collect()
    }

    /// The chats above this one, then the subagents and helpers it started.
    pub(super) fn lineage_rows(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let (above, below) = self.subagent_list.family(&open.thread.id);
        let total = above.len() + below.len();
        let shown = LINEAGE_FIRST + self.details_rows.more_lineage;
        let family = above
            .into_iter()
            .map(|(id, title)| (id, title, IconName::ArrowUp, false))
            .chain(below.into_iter().map(|(id, title, state)| {
                let label = SharedString::from(format!("{title} · {state}"));
                (id, label, IconName::Bot, true)
            }));
        let mut rows: Vec<AnyElement> = family
            .take(shown)
            .map(|(id, label, icon, below)| {
                row(
                    SharedString::from(format!("lineage-row-{id}")),
                    icon,
                    &label,
                    cx,
                )
                .w_full()
                .on_click(
                    cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                        if below {
                            let other = event.modifiers().secondary(cx);
                            this.open_helper(&id, other, window, cx)
                        } else {
                            this.open_thread(&id, window, cx)
                        }
                    }),
                )
                .into_any_element()
            })
            .collect();
        let hidden = total.saturating_sub(shown);
        if hidden > 0 {
            let label = format!("Show {} more", hidden.min(LINEAGE_MORE));
            rows.push(
                row("lineage-more", IconName::ChevronDown, &label, cx)
                    .w_full()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.details_rows.more_lineage += LINEAGE_MORE;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        rows
    }
}

/// What the stop button of `server` is called, and its tooltip. A terminal
/// belongs to its folder, not to one chat, so the button says so.
fn stop_words(server: &Server) -> (String, &'static str) {
    let name = format!("Stop the server on port {}", server.port);
    if server.from_terminal {
        (
            format!("{name}, started in this folder's terminal"),
            "Stop (started in this folder's terminal)",
        )
    } else {
        (name, "Stop")
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn the_card_lists_servers_in_pages_and_reset_brings_every_row_back(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let server = |port: u16| Server {
            pid: u32::from(port),
            started: "then".into(),
            name: "node".into(),
            port,
            from_terminal: false,
        };
        let mut shared = server(3000);
        assert_eq!(stop_words(&shared).1, "Stop");
        shared.from_terminal = true;
        assert_eq!(
            stop_words(&shared),
            (
                "Stop the server on port 3000, started in this folder's terminal".into(),
                "Stop (started in this folder's terminal)"
            )
        );
        let listed = |port: u16| SharedString::from(format!("server-{port}-{port}"));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |ws, cx| {
                ws.open_thread(&ids[0], window, cx);
                ws.details_over_chat = true;
                ws.settings.show_details = true;
                ws.show_servers(ids[0].clone(), (3000..3006).map(server).collect(), cx);
            });
            window.render_frame(app);
            assert!(window.try_find(listed(3003)).is_some());
            assert!(window.try_find(listed(3004)).is_none());
            window.click("servers-more", app);
            window.render_frame(app);
            assert!(window.try_find(listed(3005)).is_some());

            // Hidden, the row is not drawn; reset shows it again.
            owner.update(app, |ws, cx| {
                ws.edit_settings(|s| s.hidden_details = vec!["servers".into()], cx);
                ws.show_git_actions(true, cx);
            });
            window.render_frame(app);
            assert!(window.try_find(listed(3000)).is_none());
            owner.update(app, |ws, cx| ws.reset_details(cx));
            window.render_frame(app);
            assert!(window.try_find(listed(3000)).is_some());
            let ws = owner.read(app);
            assert!(!ws.settings.show_git_actions && ws.settings.hidden_details.is_empty());
        })
        .unwrap();
    }
}
