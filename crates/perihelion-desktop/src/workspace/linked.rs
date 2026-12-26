//! Linked items: the pull requests and issues of a chat, in its details card, with the watch
//! switch of each pull request, and the wakes a watch brings.

use gpui_kit::component::WindowExt as _;
use perihelion_engine::{LinkedItem, WatchWake};
use perihelion_git::{CommitInfo, ItemRef};

use super::ci::SessionHint;
use super::render::details_card::row as details_row;
use super::*;
use crate::workspace::header::icon_button;

/// `#12`, or the key of a Linear or Jira issue.
fn reference(item: &LinkedItem) -> String {
    perihelion_engine::tracker_url_key(&item.url).unwrap_or_else(|| format!("#{}", item.number))
}

/// What a linked item is called in the card.
fn label(item: &LinkedItem) -> String {
    let reference = reference(item);
    if item.title.is_empty() {
        reference
    } else {
        format!("{reference} {}", item.title)
    }
}

impl Workspace {
    /// Asks for a pull request or issue and links it to `thread_id`.
    pub(super) fn open_link_dialog(
        &mut self,
        thread_id: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("12, #12 or a web address"));
        input.update(cx, |state, cx| state.focus(window, cx));
        let id = thread_id.clone();
        cx.subscribe_in(&input, window, move |this, input, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.link_typed(&id, input, window, cx);
            }
        })
        .detach();
        let owner = cx.entity().downgrade();
        crate::dialogs::form(window, cx, move |form, _, _| {
            let (owner, thread_id, value) = (owner.clone(), thread_id.clone(), input.clone());
            form.title("Link pull request or issue")
                .description("Paste a pull request or issue URL, or enter 123 / #123.")
                .width(px(440.))
                .child(Input::new(&input).id("link-item-input"))
                .footer(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("link-item-cancel")
                                .outline()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("link-item").primary().label("Link").on_click(
                            move |_, window, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.link_typed(&thread_id, &value, window, cx)
                                });
                            },
                        )),
                )
        });
    }

    fn link_typed(
        &mut self,
        thread_id: &ThreadId,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = input.read(cx).value().to_string();
        window.close_dialog(cx);
        self.link_item(thread_id.clone(), text, String::new(), cx);
    }

    pub(super) fn link_item(
        &mut self,
        thread_id: ThreadId,
        input: String,
        title: String,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.link_item(&thread_id, &input, &title) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(item) => this.notice = Some(format!("Linked {}.", reference(&item)).into()),
                    Err(error) => this.fail("Couldn't link it", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Takes a link to a pull request, issue or commit, when such links open in Perihelion.
    /// One of the repository its page shows opens beside the chat; any other goes on to the browser.
    pub(super) fn open_forge_link(
        &mut self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.settings.pull_request_links_open_in_app {
            return false;
        }
        if let Some(open) = &self.open
            && let Some((account, key)) = self.engine.tracker_of_url(url, Some(&open.project.id))
        {
            self.show_tracker_issue(account, key, window, cx);
            return true;
        }
        let item = ItemRef::parse(url);
        let commit = perihelion_git::parse_commit_url(url).map(|(_, sha)| sha);
        let Some(open) = &self.open else { return false };
        if item.is_none() && commit.is_none() {
            return false;
        }
        let workdir = open.workdir.clone();
        let url = url.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            let named = item.is_some();
            let (page, commit) = cx
                .background_spawn(async move {
                    let page = named.then(|| perihelion_git::page_repo(&workdir).ok().flatten());
                    let commit = commit.and_then(|sha| perihelion_git::find_commit(&workdir, &sha));
                    (page.flatten(), commit)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match (
                    item.filter(|item| page.as_ref().is_some_and(|page| page.same(&item.repo))),
                    commit,
                ) {
                    (Some(item), _) if item.issue => this.show_issue(item, window, cx),
                    (Some(item), _) => this.show_pr(item, window, cx),
                    (None, Some(commit)) => this.show_commit(commit, window, cx),
                    (None, None) => this.open_web_link(&url, false, window, cx),
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    fn show_commit(&mut self, commit: CommitInfo, window: &mut Window, cx: &mut Context<Self>) {
        self.open_surface(Surface::Diff, window, cx);
        if let Some((review, _)) = &self.review {
            review.update(cx, |review, cx| {
                review.show_commit(commit.id, commit.subject, cx)
            });
        }
    }

    /// Opens the pull request `item` names beside the chat.
    pub(super) fn show_pr(&mut self, item: ItemRef, window: &mut Window, cx: &mut Context<Self>) {
        self.open_surface(Surface::PullRequest, window, cx);
        if let Some((view, _)) = &self.pr_view {
            view.update(cx, |view, cx| {
                view.show_of(Some(item.repo), item.number, cx)
            });
        }
    }

    fn show_tracker_issue(
        &mut self,
        account: String,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel != Panel::Prs {
            self.open_prs(window, cx);
        }
        if let Some((view, _)) = &self.pr_view {
            view.update(cx, |view, cx| {
                view.show_tracker_issue(account, key, window, cx)
            });
        }
    }

    fn show_issue(&mut self, item: ItemRef, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel != Panel::Prs {
            self.open_prs(window, cx);
        }
        if let Some((view, _)) = &self.pr_view {
            view.update(cx, |view, cx| {
                view.show_issue(Some(item.repo), item.number, window, cx)
            });
        }
    }

    fn toggle_watch(&mut self, thread_id: &ThreadId, url: &str, cx: &mut Context<Self>) {
        if self.engine.watching(thread_id, url) {
            self.engine.unwatch(thread_id, url);
        } else if let Err(error) = self.engine.watch_item(thread_id, url) {
            self.fail("Couldn't watch the pull request", error);
        } else {
            self.notice = Some(
                "Watching. Perihelion checks every 2 minutes and wakes the agent while the app is open."
                    .into(),
            );
        }
        cx.notify();
    }

    fn unlink_item(&mut self, thread_id: &ThreadId, url: &str, cx: &mut Context<Self>) {
        if let Err(error) = self.engine.unlink_item(thread_id, url) {
            self.fail("Couldn't unlink it", error);
        }
        cx.notify();
    }

    /// The card's linked items, and the row that adds one.
    pub(super) fn linked_rows(&self, open: &OpenThread, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let thread_id = open.thread.id.clone();
        let items = self.engine.linked_items(&thread_id).unwrap_or_default();
        let mut rows: Vec<AnyElement> = items
            .into_iter()
            .enumerate()
            .map(|(ix, item)| self.linked_row(ix, &thread_id, item, cx))
            .collect();
        rows.push(
            details_row(
                "link-item-row",
                IconName::Link,
                "Link pull request or issue…",
                cx,
            )
            .w_full()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_link_dialog(thread_id.clone(), window, cx)
            }))
            .into_any_element(),
        );
        rows
    }

    fn linked_row(
        &self,
        ix: usize,
        thread_id: &ThreadId,
        item: LinkedItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let watched = self.engine.watching(thread_id, &item.url);
        let icon = if item.issue {
            IconName::CircleDot
        } else {
            IconName::GitPullRequest
        };
        let text = label(&item);
        let (url, id) = (item.url.clone(), thread_id.clone());
        let open_row = details_row(("linked-item", ix), icon, &text, cx)
            .flex_1()
            .tooltip(item.url.clone())
            .on_click(
                cx.listener(move |this, _, window, cx| this.open_link(&url, false, window, cx)),
            );
        let watch = (!item.issue).then(|| {
            let (url, id) = (item.url.clone(), id.clone());
            let name = if watched {
                format!("Stop watching #{}", item.number)
            } else {
                format!("Watch #{}", item.number)
            };
            icon_button(
                ("watch-item", ix),
                if watched {
                    IconName::Eye
                } else {
                    IconName::EyeOff
                },
            )
            .size(px(32.))
            .text_color(cx.theme().muted_foreground)
            .accessibility_label(name.clone())
            .tooltip(name)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_watch(&id, &url, cx)))
        });
        let owner = cx.entity().downgrade();
        let url = item.url.clone();
        let is_issue = item.issue;
        h_flex()
            .id(("linked-line", ix))
            .w_full()
            .child(open_row)
            .children(watch)
            .context_menu(move |menu, _, _| {
                let copy = url.clone();
                let browser = url.clone();
                let menu = menu
                    .item(
                        PopupMenuItem::new("Open in browser").on_click(move |_, _, cx| {
                            let _ = crate::links::open_url(&browser, cx);
                        }),
                    )
                    .item(PopupMenuItem::new("Copy link").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(copy.clone()));
                    }));
                let act =
                    |label: &'static str,
                     run: fn(&mut Self, &ThreadId, &str, &mut Context<Self>)| {
                        let (owner, id, url) = (owner.clone(), id.clone(), url.clone());
                        PopupMenuItem::new(label).on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |this, cx| run(this, &id, &url, cx));
                        })
                    };
                let menu = if is_issue {
                    menu
                } else {
                    menu.item(act(
                        if watched { "Stop watching" } else { "Watch" },
                        Self::toggle_watch,
                    ))
                };
                menu.separator().item(act("Unlink", Self::unlink_item))
            })
            .into_any_element()
    }

    /// Watched chats that can be woken: idle and not settled.
    pub(super) fn watch_candidates(&self) -> Vec<ThreadId> {
        let mut ready = Vec::new();
        for id in self.engine.watched_threads() {
            let thread = self
                .projects
                .iter()
                .flat_map(|entry| &entry.threads)
                .find(|thread| thread.id == id);
            match thread {
                // Deleted or archived.
                None => self.engine.unwatch_all(&id),
                Some(thread) if self.thread_flags(thread).settled => self.engine.unwatch_all(&id),
                Some(_) if !self.thread_busy(&id) => ready.push(id),
                Some(_) => {}
            }
        }
        ready
    }

    /// Wakes the agent of `wake`'s chat, or gives the wake back for a later round.
    pub(super) fn deliver_wake(
        &mut self,
        wake: WatchWake,
        hint: SessionHint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Turned off, stopped, archived or deleted while the pull request was read.
        if !self.engine.wake_wanted(&wake) {
            self.engine.release_wake(&wake);
            return;
        }
        if let Some(prompt) = wake.prompt.clone() {
            let thread = self
                .projects
                .iter()
                .flat_map(|entry| &entry.threads)
                .find(|thread| thread.id == wake.thread)
                .cloned();
            let target = thread.and_then(|thread| {
                let workdir = self.engine.workdir(&thread).ok()?;
                let (choice, model) = self.agent_for(&thread.project_id, hint)?;
                Some((
                    TurnTarget {
                        thread_id: wake.thread.clone(),
                        workdir,
                        model,
                        options: Vec::new(),
                    },
                    choice,
                ))
            });
            let sent = !self.thread_busy(&wake.thread)
                && target.is_some_and(|(target, choice)| {
                    self.launch_turn(target, choice, prompt, Vec::new(), window, cx)
                });
            if !sent {
                self.engine.release_wake(&wake);
                return;
            }
            if let Err(error) = self.engine.wake_delivered(&wake) {
                log::warn!("could not save what a watch sent: {error}");
            }
            self.notify_thread(
                &wake.thread,
                NoticeKind::Other,
                "has news on a watched pull request; Perihelion woke the agent",
                cx,
            );
        }
        if let Some(ended) = wake.ended {
            self.notice = Some(ended.into());
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext};

    #[gpui_kit::test]
    fn a_linked_pull_request_is_watched_until_the_chat_settles(cx: &mut TestAppContext) {
        let (owner, _window, ids, dirs) = window_with_chats(cx, &["One", "Two"]);
        for args in [
            vec!["init", "-q"],
            vec!["remote", "add", "origin", "git@github.com:o/r.git"],
        ] {
            let done = std::process::Command::new("git")
                .args(args)
                .current_dir(dirs[1].path())
                .status()
                .unwrap();
            assert!(done.success());
        }
        owner.update(cx, |view, cx| {
            let id = &ids[0];
            let item = view.engine.link_item(id, "#7", "Fix it").unwrap();
            assert_eq!(item.url, "https://github.com/o/r/pull/7");
            assert_eq!(super::label(&item), "#7 Fix it");
            view.toggle_watch(id, &item.url, cx);
            assert_eq!(view.watch_candidates(), std::slice::from_ref(id));
            view.settle_thread(id, true, cx);
            assert!(view.watch_candidates().is_empty());
            view.toggle_watch(id, &item.url, cx);
            view.unlink_item(id, &item.url, cx);
            assert!(view.engine.watched_threads().is_empty());
        });
    }

    #[gpui_kit::test]
    fn enter_in_the_link_dialog_links_what_was_typed(cx: &mut TestAppContext) {
        use gpui_kit::{component::WindowExt as _, test::TestWindowExt as _};
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_link_dialog(ids[0].clone(), window, cx)
            });
            window.render_frame(app);
        })
        .unwrap();
        for key in ["7", "enter"] {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.press(key, app);
            })
            .unwrap();
            cx.run_until_parked();
        }
        cx.update_window(window, |_, window, app| {
            assert!(!window.has_active_dialog(app));
            // The folder has no remote, so the link is refused, but it was asked for.
            let notice = owner.read(app).notice.clone().unwrap_or_default();
            assert!(notice.contains("link it"), "{notice}");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_pasted_tracker_address_links_and_opens_on_the_issues_page(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        // A connected account without its key: nothing is asked of Jira.
        let url = "https://acme.atlassian.net/browse/OPS-3";
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                let saved = r#"{"accounts":[{"id":"a","kind":"jira","name":"Kim","user":"u",
                    "site":"acme.atlassian.net","email":"kim@example.com","secret":[]}]}"#;
                view.engine
                    .store()
                    .set_setting("issue_trackers", saved)
                    .unwrap();
                view.open_thread(&ids[0], window, cx);
                let item = view.engine.link_item(&ids[0], url, "Printer").unwrap();
                assert_eq!(super::label(&item), "OPS-3 Printer");
                view.settings.pull_request_links_open_in_app = true;
                assert!(view.open_forge_link(url, window, cx));
                assert!(view.panel == super::Panel::Prs);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn git_actions_stay_hidden_until_turned_on(cx: &mut TestAppContext) {
        let (owner, _window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        owner.update(cx, |view, cx| {
            assert!(!view.details_item("git"));
            assert!(view.details_item("branch"));
            view.show_git_actions(true, cx);
            assert!(view.details_item("git"));
            assert!(view.engine.settings().unwrap().show_git_actions);
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_fork_clones_link_outside_its_page_goes_to_the_browser(cx: &mut TestAppContext) {
        let name =
            "workspace::linked::tests::a_fork_clones_link_outside_its_page_goes_to_the_browser";
        if crate::pr_view::tests::fork_clone(name).is_none() {
            return;
        }
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
        for args in [
            &["init", "-q"][..],
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        ] {
            let done = std::process::Command::new("git")
                .args(args)
                .current_dir(dirs[1].path())
                .status()
                .unwrap();
            assert!(done.success());
        }
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                view.settings.pull_request_links_open_in_app = true;
                assert!(view.open_forge_link("https://github.com/o/r/pull/3", window, cx));
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            cx.opened_url().as_deref(),
            Some("https://github.com/o/r/pull/3")
        );
    }

    #[gpui_kit::test]
    fn a_commit_link_opens_in_the_changes_panel(cx: &mut TestAppContext) {
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
        let git = |args: &[&str]| {
            let done = std::process::Command::new("git")
                .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(dirs[1].path())
                .output()
                .unwrap();
            assert!(done.status.success());
            String::from_utf8(done.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "Say why"]);
        let url = format!(
            "https://github.com/o/r/commit/{}",
            git(&["rev-parse", "HEAD"])
        );
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                view.settings.pull_request_links_open_in_app = false;
                assert!(!view.open_forge_link(&url, window, cx));
                view.settings.pull_request_links_open_in_app = true;
                assert!(!view.open_forge_link("https://example.com/", window, cx));
                view.open_link(&url, false, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        owner.update(cx, |view, cx| {
            let (review, _) = view.review.as_ref().unwrap();
            assert_eq!(review.read(cx).scope_label(), "Say why");
        });
    }
}
