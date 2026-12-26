use super::*;
use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

/// A window with two chats, the first one open.
struct Fixture {
    owner: Entity<Workspace>,
    window: AnyWindowHandle,
    chats: Vec<ThreadId>,
    _dirs: [tempfile::TempDir; 2],
}

impl Fixture {
    fn new(cx: &mut TestAppContext) -> Self {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine.complete_onboarding().unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let chats = ["One", "Two"]
            .map(|title| {
                engine
                    .create_thread(&project.id, title, Isolation::ProjectRoot)
                    .unwrap()
                    .id
            })
            .to_vec();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let this = Self {
            owner: owner.unwrap(),
            window: frame.into(),
            chats,
            _dirs: [data, folder],
        };
        this.with(cx, |view, window, cx| {
            window.activate_window();
            let first = this.chats[0].clone();
            view.open_thread(&first, window, cx);
            view.notice = None;
        });
        cx.run_until_parked();
        this
    }

    fn with<R>(
        &self,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> R {
        cx.update_window(self.window, |_, window, app| {
            self.owner.update(app, |view, cx| {
                cx.notify();
                act(view, window, cx)
            })
        })
        .unwrap()
    }

    /// Draws a frame, which is when the lines are heard.
    fn draw<R>(&self, cx: &mut TestAppContext, act: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        cx.run_until_parked();
        cx.update_window(self.window, |_, window, app| {
            window.render_frame(app);
            act(window, app)
        })
        .unwrap()
    }

    fn say(&self, cx: &mut TestAppContext, line: Option<&str>) {
        let line = line.map(|line| SharedString::from(line.to_owned()));
        self.with(cx, |view, _, _| view.notice = line);
        self.draw(cx, |_, _| ());
    }

    fn start(&self, cx: &mut TestAppContext, line: &str) {
        self.with(cx, |view, _, _| view.progress(line.to_owned()));
        self.draw(cx, |_, _| ());
    }

    /// The words of the toasts on screen, the front one first.
    fn toasts(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.draw(cx, |_, _| ());
        cx.update(|app| {
            let view = self.owner.read(app);
            view.toasts
                .shown(&view.chats_on_screen())
                .into_iter()
                .rev()
                .filter(|(_, _, status)| *status != ToastTransitionStatus::Ending)
                .map(|(_, toast, _)| toast.said.to_string())
                .collect()
        })
    }

    fn pass(&self, cx: &mut TestAppContext, time: Duration) {
        // A frame first, so the time of a new toast starts now.
        self.draw(cx, |_, _| ());
        cx.executor().advance_clock(time);
        cx.run_until_parked();
    }
}

const SECOND: Duration = Duration::from_secs(1);

#[gpui_kit::test]
fn a_new_toast_goes_in_front_and_none_takes_back_only_its_own(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.say(cx, Some("First"));
    t.start(cx, "Second…");
    assert_eq!(t.toasts(cx), ["Second…", "First"]);
    let notice = t.with(cx, |view, _, _| view.notice.clone());
    assert_eq!(notice.as_deref(), Some("Second…"));

    t.say(cx, None);
    assert_eq!(t.toasts(cx), ["First"]);

    // Progress gives way to what comes of it.
    t.start(cx, "Pushing…");
    t.say(cx, Some("Pushed."));
    assert_eq!(t.toasts(cx), ["Pushed.", "First"]);
    // Said again, it comes to the front instead of standing twice.
    t.say(cx, Some("First"));
    assert_eq!(t.toasts(cx), ["First", "Pushed."]);
}

#[gpui_kit::test]
fn the_time_runs_but_not_under_the_pointer(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.say(cx, Some("Saved to project memory"));
    t.pass(cx, SECOND * 4);
    assert_eq!(t.toasts(cx).len(), 1);
    t.pass(cx, SECOND * 3);
    assert!(t.toasts(cx).is_empty());
    let notice = t.with(cx, |view, _, _| view.notice.clone());
    assert_eq!(notice, None, "so the same words make a toast again");

    t.say(cx, Some("Saved to project memory"));
    t.pass(cx, SECOND);
    let id = t.with(cx, |view, _, _| view.toasts.next);
    let toast = SharedString::from(format!("toast-{id}"));
    t.draw(cx, |window, app| window.hover(toast.clone(), app));
    t.pass(cx, SECOND * 30);
    assert_eq!(t.toasts(cx).len(), 1);
    t.draw(cx, |window, app| window.hover("new-chat", app));
    t.pass(cx, SECOND * 7);
    assert!(t.toasts(cx).is_empty());
}

#[gpui_kit::test]
fn an_error_goes_after_five_seconds_unless_it_is_to_stay(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.with(cx, |view, _, _| {
        view.fail("Couldn't link it", "no such issue")
    });
    let (kind, title, description) = t.draw(cx, |_, app| {
        let view = t.owner.read(app);
        let (_, toast) = view.toasts.front(&view.chats_on_screen()).unwrap();
        (toast.kind, toast.title.clone(), toast.description.clone())
    });
    assert_eq!(kind, Kind::Error);
    assert_eq!(title, "Couldn't link it");
    assert_eq!(description.as_deref(), Some("no such issue"));
    t.pass(cx, SECOND * 7);
    assert!(t.toasts(cx).is_empty());

    // A git step that worked stays longer.
    t.with(cx, |view, _, _| view.succeed("Pushed."));
    t.pass(cx, SECOND * 8);
    assert_eq!(t.toasts(cx), ["Pushed."]);
    t.pass(cx, SECOND * 4);
    assert!(t.toasts(cx).is_empty());

    t.with(cx, |view, _, _| {
        view.fail_and_keep("Couldn't push", "rejected")
    });
    t.pass(cx, SECOND * 60);
    assert_eq!(t.toasts(cx), ["Couldn't push: rejected"]);
}

#[gpui_kit::test]
fn escape_and_the_cross_close_a_toast(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.say(cx, Some("First"));
    t.say(cx, Some("Second"));
    t.pass(cx, SECOND);
    let id = t.with(cx, |view, _, _| view.toasts.next);
    t.draw(cx, |window, app| {
        window.click(SharedString::from(format!("toast-close-{id}")), app)
    });
    assert_eq!(t.toasts(cx), ["First"]);
    assert_eq!(t.with(cx, |view, _, _| view.notice.clone()), None);

    // F6 reaches the toast, and Escape closes it.
    t.with(cx, |view, window, cx| view.focus_content(window, cx));
    let front = t.draw(cx, |window, app| {
        for _ in 0..6 {
            window.press("f6", app);
            window.render_frame(app);
            if t.owner.read(app).focused_area(window, app) == Some(focus::Area::Toasts) {
                return true;
            }
        }
        false
    });
    assert!(front);
    t.draw(cx, |window, app| window.press("escape", app));
    assert!(t.toasts(cx).is_empty());
}

#[gpui_kit::test]
fn a_long_error_is_clamped_and_copied_whole(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    let reason = "the remote rejected the push ".repeat(12);
    t.with(cx, |view, _, _| view.fail("Couldn't push", &reason));
    t.pass(cx, SECOND);
    let id = t.with(cx, |view, _, _| view.toasts.next);
    let more = SharedString::from(format!("toast-more-{id}"));
    let short = t.draw(cx, |window, _| {
        window
            .find(SharedString::from(format!("toast-{id}")))
            .bounds()
    });
    t.draw(cx, |window, app| window.click(more.clone(), app));
    let long = t.draw(cx, |window, _| {
        window
            .find(SharedString::from(format!("toast-{id}")))
            .bounds()
    });
    assert!(long.size.height > short.size.height);
    t.draw(cx, |window, app| {
        window.click(SharedString::from(format!("toast-copy-{id}")), app)
    });
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(reason.as_str()));
}

#[gpui_kit::test]
fn a_toast_about_one_chat_is_not_shown_in_another(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    let [first, second] = [t.chats[0].clone(), t.chats[1].clone()];
    t.with(cx, |view, _, _| {
        view.notice_about(&first, "The turn stopped")
    });
    assert_eq!(t.toasts(cx), ["The turn stopped"]);
    t.with(cx, |view, window, cx| view.open_thread(&second, window, cx));
    assert!(t.toasts(cx).is_empty());
    let first = t.chats[0].clone();
    t.with(cx, |view, window, cx| view.open_thread(&first, window, cx));
    assert_eq!(t.toasts(cx), ["The turn stopped"]);
}

#[gpui_kit::test]
fn a_toast_with_something_to_press_stays(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.start(cx, super::super::thread_repos::SUBMODULES_NOTICE);
    t.pass(cx, SECOND * 60);
    assert_eq!(t.toasts(cx).len(), 1);
    t.draw(cx, |window, _| {
        assert!(window.try_find("stop-submodules").is_some())
    });
}

#[gpui_kit::test]
fn a_toast_dragged_away_goes(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.say(cx, Some("First"));
    t.pass(cx, SECOND);
    let id = t.with(cx, |view, _, _| view.toasts.next);
    let toast = SharedString::from(format!("toast-{id}"));
    let drag = |cx: &mut TestAppContext, by: Point<Pixels>| {
        t.draw(cx, |window, app| {
            let from = window.find(toast.clone()).bounds().center();
            window.drag(from, from + by, app);
        });
        t.toasts(cx).len()
    };
    // Back to the left is no way out, and neither is a small move.
    assert_eq!(drag(cx, point(px(-200.), px(0.))), 1);
    assert_eq!(drag(cx, point(px(20.), px(0.))), 1);
    assert_eq!(drag(cx, point(px(120.), px(0.))), 0);
}

#[gpui_kit::test]
fn what_settings_says_is_a_toast(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.with(cx, |view, window, cx| view.open_settings(window, cx));
    t.draw(cx, |_, app| {
        let (view, _) = t.owner.read(app).settings_view.as_ref().unwrap();
        view.clone().update(app, |view, cx| {
            *view.toast_lines()[0] = Some("Couldn't save settings: disk full".into());
            cx.notify();
        });
    });
    t.draw(cx, |_, _| ());
    let said = |cx: &mut TestAppContext| {
        cx.update(|app| {
            let view = t.owner.read(app);
            view.toasts
                .front(&view.chats_on_screen())
                .map(|(_, toast)| (toast.kind, toast.said.to_string()))
        })
    };
    let expected = (Kind::Error, "Couldn't save settings: disk full".to_owned());
    assert_eq!(said(cx), Some(expected));
    t.pass(cx, SECOND * 7);
    assert_eq!(said(cx), None);
    t.draw(cx, |_, app| {
        let (view, _) = t.owner.read(app).settings_view.as_ref().unwrap();
        view.clone()
            .update(app, |view, _| assert_eq!(*view.toast_lines()[0], None));
    });
}

#[test]
fn a_line_says_its_own_kind() {
    assert_eq!(kind_of("Couldn't save the setting: no"), Kind::Error);
    assert_eq!(kind_of("Fetching origin…"), Kind::Info);
    assert_eq!(kind_of("Not sent: the agent is at work."), Kind::Warning);
    assert_eq!(kind_of("Goal cleared."), Kind::Info);
    assert_eq!(parts_of(Kind::Info, "Goal: ship it"), None);
}

impl Fixture {
    fn open_panel(&self, cx: &mut TestAppContext, surface: Surface, maximized: bool) {
        self.with(cx, |view, window, cx| {
            view.open_surface(surface, window, cx);
            if maximized {
                view.toggle_panel_size(window, cx);
            }
        });
        self.draw(cx, |_, _| ());
    }

    /// Whether the native views are out of the way of a toast.
    fn over_page(&self, cx: &mut TestAppContext) -> bool {
        self.draw(cx, |_, _| ());
        cx.update(|app| self.owner.read(app).toasts.over_page)
    }

    /// Every toast still mounted, shown or not.
    fn mounted(&self, cx: &mut TestAppContext) -> usize {
        self.draw(cx, |_, _| ());
        cx.update(|app| self.owner.read(app).toasts.manager.len())
    }
}

#[gpui_kit::test]
fn the_app_waits_for_the_next_end_only_while_time_runs(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    let waits = |cx: &mut TestAppContext| {
        t.draw(cx, |_, _| ());
        cx.update(|app| t.owner.read(app).toasts.waits_on_time())
    };
    t.start(cx, "Fetching origin…");
    t.pass(cx, SECOND);
    assert!(!waits(cx), "nothing to wait for");
    t.say(cx, Some("Saved to project memory"));
    t.pass(cx, SECOND);
    assert!(waits(cx));
    let id = t.with(cx, |view, _, _| view.toasts.next);
    t.draw(cx, |window, app| {
        window.hover(SharedString::from(format!("toast-{id}")), app)
    });
    assert!(!waits(cx), "the time stands still under the pointer");
}

#[gpui_kit::test]
fn a_toast_that_is_not_shown_keeps_its_time(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    let [first, second] = [t.chats[0].clone(), t.chats[1].clone()];
    t.with(cx, |view, _, _| view.notice_about(&second, "Two stopped"));
    t.pass(cx, SECOND * 30);
    t.with(cx, |view, window, cx| view.open_thread(&second, window, cx));
    assert_eq!(t.toasts(cx), ["Two stopped"]);

    // Behind Settings it is not shown either.
    t.with(cx, |view, window, cx| view.open_settings(window, cx));
    t.pass(cx, SECOND * 30);
    t.with(cx, |view, window, cx| view.open_thread(&second, window, cx));
    assert_eq!(t.toasts(cx), ["Two stopped"]);

    // Beside the chat in the split view it is.
    t.with(cx, |view, window, cx| {
        view.open_thread(&first, window, cx);
        view.open_split(&second, cx);
    });
    assert_eq!(t.toasts(cx), ["Two stopped"]);
    t.pass(cx, SECOND * 7);
    assert_eq!(t.mounted(cx), 0);

    // A hidden one goes with its chat.
    let second = t.chats[1].clone();
    t.with(cx, |view, _, cx| {
        view.split = None;
        view.notice_about(&second, "Two stopped again");
        cx.notify();
    });
    t.draw(cx, |_, _| ());
    t.with(cx, |view, _, _| {
        view.engine.archive_thread(&second, false).unwrap();
        view.reload_projects();
    });
    t.pass(cx, SECOND);
    assert_eq!(t.mounted(cx), 0);
}

#[gpui_kit::test]
fn the_same_words_about_another_chat_are_another_toast(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    let [first, second] = [t.chats[0].clone(), t.chats[1].clone()];
    for chat in [&first, &second] {
        t.with(cx, |view, _, _| view.notice_about(chat, "The turn stopped"));
        t.draw(cx, |_, _| ());
    }
    assert_eq!(t.toasts(cx), ["The turn stopped"]);
    t.with(cx, |view, window, cx| view.open_thread(&second, window, cx));
    assert_eq!(t.toasts(cx), ["The turn stopped"]);
}

#[gpui_kit::test]
fn an_action_takes_back_only_its_own_progress(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.start(cx, "Preparing worktree…");
    t.with(cx, |view, _, _| {
        view.fail_and_keep("Couldn't push", "rejected")
    });
    t.draw(cx, |_, _| ());
    // The worktree is ready.
    t.say(cx, None);
    assert_eq!(t.toasts(cx), ["Couldn't push: rejected"]);
}

#[gpui_kit::test]
fn a_toast_goes_with_the_screen_that_said_it(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.with(cx, |view, window, cx| {
        view.open_onboarding(window, cx);
        let (welcome, _) = view.onboarding.as_ref().unwrap();
        welcome.update(cx, |welcome, cx| {
            *welcome.toast_lines()[1] = Some("Checking the agents…".into());
            cx.notify();
        });
    });
    assert_eq!(t.toasts(cx), ["Checking the agents…"]);
    t.with(cx, |view, _, _| {
        view.panel = Panel::Chat;
        view.onboarding = None;
    });
    t.pass(cx, SECOND);
    assert_eq!(t.mounted(cx), 0);

    t.with(cx, |view, window, cx| {
        view.open_settings(window, cx);
        let (settings, _) = view.settings_view.as_ref().unwrap();
        settings.update(cx, |settings, cx| {
            *settings.toast_lines()[1] = Some("Looking…".into());
            cx.notify();
        });
    });
    assert_eq!(t.toasts(cx), ["Looking…"]);
    t.with(cx, |view, _, _| {
        view.panel = Panel::Chat;
        view.settings_view = None;
    });
    t.pass(cx, SECOND);
    assert_eq!(t.mounted(cx), 0);
}

#[gpui_kit::test]
fn an_emptied_stack_forgets_the_pointer(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.say(cx, Some("First"));
    t.pass(cx, SECOND);
    let id = t.with(cx, |view, _, _| view.toasts.next);
    t.draw(cx, |window, app| {
        window.hover(SharedString::from(format!("toast-{id}")), app);
        window.render_frame(app);
        window.click(SharedString::from(format!("toast-close-{id}")), app)
    });
    t.pass(cx, SECOND);
    assert_eq!(t.mounted(cx), 0);
    // The pointer has not moved since, and the next toast is not under it yet.
    t.say(cx, Some("Second"));
    t.pass(cx, SECOND * 7);
    assert!(t.toasts(cx).is_empty());
}

#[gpui_kit::test]
fn only_a_toast_that_goes_by_itself_hides_a_maximized_page(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.open_panel(cx, Surface::Device(0), true);
    t.with(cx, |view, _, _| {
        view.fail_and_keep("Couldn't push", "rejected")
    });
    assert!(!t.over_page(cx));
    t.start(cx, "Fetching origin…");
    assert!(!t.over_page(cx));
    t.say(cx, Some("Saved to project memory"));
    assert!(t.over_page(cx));
    t.pass(cx, SECOND * 7);
    assert!(!t.over_page(cx));
}

#[gpui_kit::test]
fn a_toast_is_not_left_under_a_native_view(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    // A device docked beside the chat: the toast stands left of it.
    t.open_panel(cx, Surface::Device(0), false);
    t.say(cx, Some("First"));
    t.pass(cx, SECOND);
    let id = t.with(cx, |view, _, _| view.toasts.next);
    let toast = t.draw(cx, |window, _| {
        window
            .find(SharedString::from(format!("toast-{id}")))
            .bounds()
    });
    let dock = px(1200.) - toast.right();
    assert!(dock > px(200.), "{dock:?}");

    // A visual in full screen is a native page over the whole window.
    let chat = t.chats[0].clone();
    t.with(cx, |view, window, cx| {
        view.focus_content(window, cx);
        view.open_full_visual(chat, ItemId::generate(), "Page".into(), window, cx);
    });
    assert!(t.over_page(cx));
    t.with(cx, |view, window, cx| view.close_full_visual(window, cx));
    assert!(!t.over_page(cx));

    // An agent's browser tab that fills the window.
    let chat = t.chats[0].clone();
    let slot = t.with(cx, |view, window, cx| {
        view.close_right_panel(window, cx);
        view.new_agent_tab(&chat, window, cx).unwrap()
    });
    t.open_panel(cx, Surface::AgentBrowser(slot), true);
    assert!(t.over_page(cx));
}

#[gpui_kit::test]
fn what_cannot_be_opened_is_an_error(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.with(cx, |view, _, cx| {
        assert!(!view.offer_surface(Surface::Diff, cx));
    });
    let (kind, said) = t.draw(cx, |_, app| {
        let view = t.owner.read(app);
        let (_, toast) = view.toasts.front(&view.chats_on_screen()).unwrap();
        (toast.kind, toast.said.to_string())
    });
    assert!(said.starts_with("Can't open "), "{said}");
    assert_eq!(kind, Kind::Error);
}

#[gpui_kit::test]
fn only_what_was_started_spins(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.say(cx, Some("Goal set: finish the rest…"));
    t.pass(cx, SECOND * 7);
    assert!(t.toasts(cx).is_empty());
    t.with(cx, |view, _, _| view.progress("Pushing…"));
    t.pass(cx, SECOND * 60);
    assert_eq!(t.toasts(cx), ["Pushing…"]);
}

#[gpui_kit::test]
fn a_cleanup_that_is_cancelled_or_fails_stops_spinning(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.with(cx, |view, window, cx| view.open_settings(window, cx));
    t.draw(cx, |_, _| ());
    let settings = t.with(cx, |view, _, _| {
        view.settings_view.as_ref().unwrap().0.clone()
    });
    for failed in [false, true] {
        t.draw(cx, |window, app| {
            let up = |app: &App| {
                let view = t.owner.read(app);
                view.toasts.shown(&[]).iter().any(|(_, toast, status)| {
                    *status != ToastTransitionStatus::Ending
                        && toast.said == "Removing unused worktrees…"
                })
            };
            settings.update(app, |view, cx| view.prune_worktrees(cx));
            window.render_frame(app);
            assert!(up(app));
            settings.update(app, |view, cx| match failed {
                false => view.cleanup_cancelled(cx),
                true => view.show_cleanup(Err("disk full".into()), cx),
            });
            window.render_frame(app);
            assert!(!up(app), "failed: {failed}");
        });
    }
}

#[gpui_kit::test]
fn work_left_half_done_is_said_until_dismissed(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    let chat = t.chats[1].clone();
    let failed = || perihelion_engine::Error::Invalid("conflicts".into());
    t.with(cx, |view, window, cx| {
        let conflicts = perihelion_engine::BaseUpdate::Conflicts {
            base: "main".into(),
            files: vec!["a.rs".into()],
            prompt: String::new(),
        };
        view.apply_base_update(&chat, Ok(conflicts), window, cx);
    });
    t.draw(cx, |_, _| ());
    t.with(cx, |view, window, cx| {
        view.apply_base_update(&chat, Err(failed()), window, cx)
    });
    t.draw(cx, |_, _| ());
    t.with(cx, |view, window, cx| view.merge_back(window, cx));
    t.draw(cx, |_, _| ());
    t.with(cx, |view, window, cx| {
        let stopped = perihelion_engine::ShipStep::Stopped("checks failed".into());
        view.apply_ship_step(&chat, stopped, None, window, cx);
    });
    t.pass(cx, SECOND * 60);
    assert_eq!(t.mounted(cx), 4);
    let kinds = t.draw(cx, |_, app| {
        let view = t.owner.read(app);
        let kinds = view.toasts.manager.iter().map(|(_, toast, _)| toast.kind);
        kinds.collect::<Vec<_>>()
    });
    assert_eq!(
        kinds,
        [Kind::Warning, Kind::Error, Kind::Error, Kind::Error]
    );
}

#[gpui_kit::test]
fn an_emptied_stack_lets_go_of_a_held_toast(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.say(cx, Some("First"));
    t.pass(cx, SECOND);
    t.with(cx, |view, _, cx| {
        let id = view.toasts.next;
        view.toasts.drag = Some((id, point(px(0.), px(0.)), point(px(0.), px(0.))));
        // Gone while it is held.
        view.dismiss_toast(id, cx);
    });
    t.pass(cx, SECOND);
    t.say(cx, Some("Second"));
    t.pass(cx, SECOND * 7);
    assert!(t.toasts(cx).is_empty());
}

#[gpui_kit::test]
fn an_inactive_window_keeps_its_native_view(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.open_panel(cx, Surface::Device(0), true);
    t.say(cx, Some("Saved to project memory"));
    assert!(t.over_page(cx));
    gpui_kit::VisualTestContext::from_window(t.window, cx).deactivate_window();
    assert!(!t.over_page(cx));
}

#[gpui_kit::test]
fn a_burst_keeps_twenty_waiting(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    t.with(cx, |view, _, _| {
        view.fail_and_keep("Couldn't push", "rejected")
    });
    t.draw(cx, |_, _| ());
    for n in 0..40 {
        t.say(cx, Some(&format!("Line {n}")));
    }
    t.pass(cx, SECOND);
    assert_eq!(t.mounted(cx), 21);
    let first = t.draw(cx, |_, app| {
        let view = t.owner.read(app);
        let mut said = view
            .toasts
            .manager
            .iter()
            .map(|(_, toast, _)| toast.said.to_string());
        (said.next(), said.next())
    });
    assert_eq!(
        first,
        (
            Some("Couldn't push: rejected".into()),
            Some("Line 20".into())
        )
    );
}

#[gpui_kit::test]
fn a_floating_box_keeps_below_the_toasts(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    let chat = t.chats[0].clone();
    // A device first, then an agent's browser tab, both floating.
    t.open_panel(cx, Surface::Device(0), false);
    let slot = t.with(cx, |view, window, cx| {
        view.close_right_panel(window, cx);
        view.devices.floating = Some((chat.clone(), 1));
        view.new_agent_tab(&chat, window, cx).unwrap()
    });
    for name in ["device-floating", "browser-floating"] {
        if name == "browser-floating" {
            t.with(cx, |view, window, cx| {
                view.devices.floating = None;
                view.present_agent_tab(&chat, slot, None, window, cx);
            });
        }
        let bounds = |cx: &mut TestAppContext| {
            t.pass(cx, SECOND);
            t.draw(cx, |window, _| window.find(name).bounds())
        };
        let before = bounds(cx);
        let reason = "the remote rejected the push ".repeat(12);
        t.with(cx, |view, _, _| {
            view.fail_and_keep("Couldn't push", &reason)
        });
        let covered = bounds(cx);
        let id = t.with(cx, |view, _, _| view.toasts.next);
        let toast = t.draw(cx, |window, _| {
            window
                .find(SharedString::from(format!("toast-{id}")))
                .bounds()
        });
        assert!(
            covered.top() >= toast.bottom(),
            "{name}: {covered:?} {toast:?}"
        );
        t.draw(cx, |window, app| {
            window.click(SharedString::from(format!("toast-close-{id}")), app)
        });
        t.pass(cx, SECOND);
        assert_eq!(bounds(cx), before, "{name}");
    }
}

#[gpui_kit::test]
fn what_a_link_warns_of_stays_and_what_it_cannot_do_is_an_error(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    let follow = |cx: &mut TestAppContext, link: &str| {
        t.with(cx, |view, window, cx| view.open_deep_link(link, window, cx));
        t.pass(cx, SECOND);
    };
    let kinds = |cx: &mut TestAppContext| {
        t.draw(cx, |_, app| {
            let view = t.owner.read(app);
            let kinds = view.toasts.manager.iter().map(|(_, toast, _)| toast.kind);
            kinds.collect::<Vec<_>>()
        })
    };
    follow(cx, "perihelion://new?prompt=Fix%E2%80%AE%20it");
    t.pass(cx, SECOND * 60);
    assert_eq!(kinds(cx), [Kind::Warning]);
    follow(cx, "perihelion://chat/no-such-chat");
    assert_eq!(kinds(cx), [Kind::Warning, Kind::Error]);
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn a_lost_recording_is_an_error_that_stays(cx: &mut TestAppContext) {
    let t = Fixture::new(cx);
    let (done, written) = async_channel::bounded(1);
    t.with(cx, |view, _, cx| view.recording_started(written, cx));
    let lost = "The recording could not be written. The disk is full.";
    done.try_send(Err(lost.into())).unwrap();
    t.pass(cx, SECOND * 60);
    t.draw(cx, |_, app| {
        let toasts = &t.owner.read(app).toasts;
        let up: Vec<_> = toasts.manager.iter().map(|(_, t, _)| t).collect();
        assert_eq!(up.len(), 1);
        assert_eq!((up[0].kind, up[0].said.as_ref()), (Kind::Error, lost));
    });
}
