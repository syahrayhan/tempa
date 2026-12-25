//! Linked items: the pull requests and issues of a chat, in its details card, with the watch
//! switch of each pull request, and the wakes a watch brings.

use gpui_kit::component::WindowExt as _;
use tempa_engine::{LinkedItem, WatchWake};
use tempa_git::ItemRef;

use super::ci::SessionHint;
use super::render::details_card::row as details_row;
use super::*;
use crate::pr_view::PrTarget;
use crate::workspace::header::icon_button;

/// What a linked item is called in the card.
fn label(item: &LinkedItem) -> String {
    if item.title.is_empty() {
        format!("#{}", item.number)
    } else {
        format!("#{} {}", item.number, item.title)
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
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, _| {
            let (owner, thread_id, value) = (owner.clone(), thread_id.clone(), input.clone());
            dialog
                .title("Link pull request or issue")
                .w((window.viewport_size().width - px(42.)).clamp(px(268.), px(440.)))
                .child(
                    v_flex()
                        .gap_3()
                        .child(Input::new(&input).id("link-item-input"))
                        .child(
                            h_flex().justify_end().child(
                                Button::new("link-item")
                                    .primary()
                                    .label("Link")
                                    .accessibility_label("Link")
                                    .on_click(move |_, window, cx| {
                                        let text = value.read(cx).value().to_string();
                                        window.close_dialog(cx);
                                        let _ = owner.update(cx, |this, cx| {
                                            this.link_item(
                                                thread_id.clone(),
                                                text,
                                                String::new(),
                                                cx,
                                            )
                                        });
                                    }),
                            ),
                        ),
                )
        });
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
                    Ok(item) => this.notice = Some(format!("Linked #{}.", item.number).into()),
                    Err(error) => this.fail("Couldn't link it", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Shows the pull request or issue at `url` inside Tempa when it is of the open chat's
    /// repository, and in the browser otherwise.
    pub(super) fn open_item(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let item = ItemRef::parse(url);
        let (Some(item), Some(open)) = (item, &self.open) else {
            let _ = crate::links::open_url(url, cx);
            return;
        };
        let workdir = open.workdir.clone();
        let url = url.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            let origin = cx
                .background_spawn(async move { tempa_git::origin_repo(&workdir) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if origin.as_ref() == Some(&item.repo) && !item.issue {
                    this.show_pr(item.number, window, cx);
                } else if origin.as_ref() == Some(&item.repo) {
                    this.show_issue(item.number, window, cx);
                } else if let Err(reason) = crate::links::open_url(&url, cx) {
                    this.notice = Some(reason.into());
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens pull request `number` of the open chat's repository beside the chat.
    pub(super) fn show_pr(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.open_surface(Surface::PullRequest, window, cx);
        if let Some((view, _)) = &self.pr_view {
            view.update(cx, |view, cx| view.show(PrTarget::Number(number), cx));
        }
    }

    fn show_issue(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel != Panel::Prs {
            self.open_prs(window, cx);
        }
        if let Some((view, _)) = &self.pr_view {
            view.update(cx, |view, cx| view.show_issue(number, window, cx));
        }
    }

    fn toggle_watch(&mut self, thread_id: &ThreadId, url: &str, cx: &mut Context<Self>) {
        if self.engine.watching(thread_id, url) {
            self.engine.unwatch(thread_id, url);
        } else if let Err(error) = self.engine.watch_item(thread_id, url) {
            self.fail("Couldn't watch the pull request", error);
        } else {
            self.notice = Some(
                "Watching. Tempa checks every 2 minutes and wakes the agent while the app is open."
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
            .on_click(cx.listener(move |this, _, window, cx| this.open_item(&url, window, cx)));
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

    /// Watched chats that can be woken: idle, not settled, and not on the battery saver.
    pub(super) fn watch_candidates(&self) -> Vec<ThreadId> {
        if self.settings.power_profile == PowerProfile::BatterySaver {
            return Vec::new();
        }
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
        if let Some(prompt) = wake.prompt.clone() {
            let thread = self
                .projects
                .iter()
                .flat_map(|entry| &entry.threads)
                .find(|thread| thread.id == wake.thread)
                .cloned();
            let target = thread.and_then(|thread| {
                let workdir = self.engine.workdir(&thread).ok()?;
                let (choice, model) = self.agent_for(hint)?;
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
            self.notify_thread(
                &wake.thread,
                NoticeKind::Other,
                "has news on a watched pull request; Tempa woke the agent",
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
    use gpui_kit::TestAppContext;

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
            assert_eq!(view.watch_candidates(), [id.clone()]);
            view.settle_thread(id, true, cx);
            assert!(view.watch_candidates().is_empty());
            view.toggle_watch(id, &item.url, cx);
            view.unlink_item(id, &item.url, cx);
            assert!(view.engine.watched_threads().is_empty());
        });
    }
}
