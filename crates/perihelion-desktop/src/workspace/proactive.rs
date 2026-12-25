//! Opening a panel on its own when a turn leaves something to look at.

use super::*;
use perihelion_git::ItemRef;

impl Workspace {
    /// With the setting on, opens the pull request panel when a pull request was newly linked to
    /// the open chat, unless the user changed the panel since the chat was opened or its turn
    /// began.
    pub(super) fn offer_pull_requests(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        // Taken with the setting off too: turning it on later opens nothing old.
        let pulls = match self.engine.take_new_pulls(&id) {
            Ok(pulls) => pulls,
            Err(error) => {
                log::warn!("couldn't read the links of {id}: {error}");
                return;
            }
        };
        if pulls.is_empty() || !self.settings.open_changes_proactively {
            return;
        }
        // One pull request opens itself, more open their list.
        let only = match &pulls[..] {
            [one] => ItemRef::parse(&one.url),
            _ => None,
        };
        let handle = self.window_handle;
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let open = this.open.as_ref().map(|open| &open.thread.id);
                    let elsewhere = open != Some(&id) || this.panel != Panel::Chat;
                    if elsewhere
                        || this.right.moved(&id)
                        || this
                            .tabs_mut()
                            .is_some_and(|tabs| tabs.all.contains(&Surface::PullRequest))
                    {
                        return;
                    }
                    match only {
                        Some(item) => this.show_pr(item, window, cx),
                        None => this.open_surface(Surface::PullRequest, window, cx),
                    }
                    // Its own opening is not the user's.
                    this.right.note(&id);
                    cx.notify();
                })
            });
        });
    }

    /// With the setting on, shows the changes of the turn `ordinal` that just finished in
    /// `thread_id`,
    /// unless the user is looking at something else.
    pub(super) fn open_changes_after_turn(
        &mut self,
        thread_id: &ThreadId,
        ordinal: u32,
        cx: &mut Context<Self>,
    ) {
        if !self.settings.open_changes_proactively {
            return;
        }
        let engine = self.engine.clone();
        let thread_id = thread_id.clone();
        let handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let id = thread_id.clone();
            let changed = cx
                .background_spawn(async move {
                    // A chat with a pull request shows that instead.
                    !engine
                        .linked_items(&id)
                        .is_ok_and(|items| items.iter().any(|item| !item.issue))
                        && engine.last_turn_changed(&id, ordinal).unwrap_or(false)
                })
                .await;
            if !changed {
                return;
            }
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let open = this.open.as_ref().map(|open| &open.thread.id);
                    if open == Some(&thread_id) && this.panel == Panel::Chat {
                        this.open_review(window, cx);
                        this.right.note(&thread_id);
                        cx.notify();
                    }
                })
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::right_panel::Surface;
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext};

    #[gpui_kit::test]
    fn a_new_linked_pull_request_opens_its_panel_once(cx: &mut TestAppContext) {
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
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
        let has_tab = |cx: &mut TestAppContext| {
            owner.update(cx, |view, _| {
                view.tabs_mut()
                    .is_some_and(|tabs| tabs.all.contains(&Surface::PullRequest))
            })
        };
        let offer = |cx: &mut TestAppContext| {
            owner.update(cx, |view, cx| view.offer_pull_requests(cx));
            cx.run_until_parked();
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                view.engine.link_item(&ids[0], "#7", "Fix it").unwrap();
            });
        })
        .unwrap();
        offer(cx);
        // Off by default.
        assert!(!has_tab(cx));
        owner.update(cx, |view, _| {
            view.settings.open_changes_proactively = true;
            view.engine.link_item(&ids[0], "#8", "And that").unwrap();
        });
        offer(cx);
        assert!(has_tab(cx));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.close_surface(Surface::PullRequest, window, cx);
            });
        })
        .unwrap();
        offer(cx);
        assert!(!has_tab(cx));
        // Unlinking one brings nothing new.
        owner.update(cx, |view, _| {
            view.engine
                .unlink_item(&ids[0], "https://github.com/o/r/pull/8")
                .unwrap();
        });
        let reopen = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| view.open_thread(&ids[0], window, cx));
            })
            .unwrap();
        };
        reopen(cx);
        offer(cx);
        assert!(!has_tab(cx));
        // A new one while the user is on another tab is left alone.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx);
                view.engine.link_item(&ids[0], "#9", "More").unwrap();
            });
        })
        .unwrap();
        offer(cx);
        assert!(!has_tab(cx));
        // Seen again, the next new one opens.
        reopen(cx);
        owner.update(cx, |view, _| {
            view.engine.link_item(&ids[0], "#10", "Last").unwrap();
        });
        offer(cx);
        assert!(has_tab(cx));
    }
}
