//! Settings lies over the page: keys stay in it, and closing it loses nothing.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, Window, test::TestWindowExt as _,
};
use perihelion_engine::Engine;

use super::shortcuts::tests::window_with_chats;
use super::{Panel, Workspace};

fn frame<R>(
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
    act: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    cx.run_until_parked();
    let result = cx
        .update_window(window, |_, window, app| {
            window.render_frame(app);
            act(window, app)
        })
        .unwrap();
    cx.run_until_parked();
    result
}

fn settings_open(owner: &Entity<Workspace>, app: &App) -> bool {
    owner.read(app).panel == Panel::Settings
}

fn key(name: &str) -> String {
    let main = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    format!("{main}-{name}")
}

#[gpui_kit::test]
fn keys_do_not_reach_the_page_behind(cx: &mut TestAppContext) {
    let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
    frame(window, cx, |w, app| {
        owner.update(app, |view, cx| view.open_thread(&ids[0], w, cx));
        w.press(&key(","), app);
    });
    for name in ["j", "b", "2", "shift-]", "t"] {
        frame(window, cx, |w, app| w.press(&key(name), app));
        frame(window, cx, |w, app| {
            let view = owner.read(app);
            assert!(view.panel == Panel::Settings, "{name}");
            assert!(!view.terminal_open, "{name}");
            assert!(view.sidebar_open, "{name}");
            assert_eq!(view.open.as_ref().unwrap().thread.id, ids[0], "{name}");
            let settings = view.settings_view.as_ref().unwrap().0.read(app).trap();
            assert!(settings.contains_focused(w, app), "{name}");
        });
    }
    // Undo would act on a chat that nobody sees.
    frame(window, cx, |_, app| {
        owner.update(app, |view, cx| view.toggle_pin(&ids[0], cx))
    });
    frame(window, cx, |w, app| w.press(&key("z"), app));
    frame(window, cx, |_, app| {
        assert_eq!(owner.read(app).settings.pinned_threads.len(), 1)
    });
    // Tab goes around inside the window.
    for _ in 0..60 {
        frame(window, cx, |w, app| {
            w.press("tab", app);
            let settings = &owner.read(app).settings_view.as_ref().unwrap().0;
            assert!(settings.read(app).trap().contains_focused(w, app));
        });
    }
    frame(window, cx, |w, app| w.press("escape", app));
    frame(window, cx, |_, app| assert!(!settings_open(&owner, app)));
}

#[gpui_kit::test]
fn escape_empties_the_search_before_it_closes(cx: &mut TestAppContext) {
    let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
    frame(window, cx, |w, app| w.press(&key(","), app));
    frame(window, cx, |w, app| w.press("/", app));
    frame(window, cx, |w, app| w.input("motion", app));
    let search = |app: &App| {
        let view = &owner.read(app).settings_view.as_ref().unwrap().0;
        view.read(app).search_text(app)
    };
    frame(window, cx, |w, app| {
        assert_eq!(search(app), "motion");
        w.press("escape", app);
    });
    frame(window, cx, |w, app| {
        assert!(settings_open(&owner, app));
        assert_eq!(search(app), "");
        // Picking a result empties the box too.
        w.input("motion", app);
    });
    frame(window, cx, |w, app| w.press("enter", app));
    frame(window, cx, |w, app| {
        assert_eq!(search(app), "");
        w.press("escape", app);
    });
    frame(window, cx, |_, app| assert!(!settings_open(&owner, app)));
}

#[gpui_kit::test]
fn a_kept_view_shows_the_unsaved_theme_again(cx: &mut TestAppContext) {
    let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
    let view = |app: &App| owner.read(app).settings_view.as_ref().unwrap().0.clone();
    frame(window, cx, |w, app| w.press(&key(","), app));
    let first = frame(window, cx, |w, app| {
        let first = view(app);
        first.update(app, |view, cx| {
            view.type_workflow_prompt("Review", w, cx);
            view.leave_a_theme_unsaved(w, cx);
            assert!(view.edits_a_theme());
        });
        first
    });
    frame(window, cx, |w, app| {
        owner.update(app, |view, cx| view.close_settings(w, cx));
    });
    frame(window, cx, |w, app| {
        assert!(!first.read(app).edits_a_theme());
        w.press(&key(","), app);
    });
    frame(window, cx, |_, app| {
        assert_eq!(first, view(app));
        assert!(first.read(app).edits_a_theme());
    });
}

#[gpui_kit::test]
fn typed_text_is_still_there_when_settings_opens_again(cx: &mut TestAppContext) {
    let (owner, window, _ids, dirs) = window_with_chats(cx, &["One"]);
    let view = |app: &App| owner.read(app).settings_view.as_ref().unwrap().0.clone();
    frame(window, cx, |w, app| w.press(&key(","), app));
    let first = frame(window, cx, |w, app| {
        let first = view(app);
        assert!(!first.read(app).unfinished(app));
        w.press("escape", app);
        first
    });
    frame(window, cx, |w, app| w.press(&key(","), app));
    let second = frame(window, cx, |w, app| {
        let second = view(app);
        assert_ne!(first, second, "nothing typed: read everything again");
        second.update(app, |view, cx| view.type_workflow_prompt("Review", w, cx));
        assert!(second.read(app).unfinished(app));
        w.press("escape", app);
        second
    });
    // Another part of the app saves something meanwhile.
    let engine = Engine::open(dirs[0].path()).unwrap();
    engine
        .update_settings(|s| s.message_width = perihelion_engine::ChatWidth::Wide)
        .unwrap();
    frame(window, cx, |w, app| w.press(&key(","), app));
    frame(window, cx, |_, app| {
        assert_eq!(second, view(app));
        assert_eq!(second.read(app).workflow_prompt(app), "Review");
        assert_eq!(
            second.read(app).chat_width(),
            perihelion_engine::ChatWidth::Wide
        );
    });
}

#[gpui_kit::test]
fn restoring_defaults_keeps_the_mode_of_the_system(cx: &mut TestAppContext) {
    let (owner, window, _ids, dirs) = window_with_chats(cx, &["One"]);
    let dark = frame(window, cx, |w, app| {
        w.press(&key(","), app);
        crate::theme::system_is_dark(w)
    });
    frame(window, cx, |w, app| {
        let view = owner.read(app).settings_view.as_ref().unwrap().0.clone();
        view.update(app, |view, cx| view.restore_for_test(w, cx));
        assert_eq!(app.theme().is_dark(), dark);
    });
    let saved = Engine::open(dirs[0].path()).unwrap().settings().unwrap();
    assert!(saved.follow_system_appearance);
    assert_eq!(saved.dark_mode, dark);
}

#[gpui_kit::test]
fn a_hidden_navigation_entry_leaves_the_sidebar(cx: &mut TestAppContext) {
    let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
    frame(window, cx, |window, app| {
        assert!(window.try_find("open-usage-overview").is_some());
        owner.update(app, |this, _| {
            this.settings.hidden_navigation = vec!["usage".into()];
        });
        window.render_frame(app);
        assert!(window.try_find("open-usage-overview").is_none());
        assert!(window.try_find("open-pull-requests").is_some());
    });
}

// Nothing here reaches `gh`: the status is not read in tests and removing a token asks nothing.
#[gpui_kit::test]
fn a_saved_github_token_is_listed_and_removed(cx: &mut TestAppContext) {
    let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
    frame(window, cx, |_, app| {
        let row = perihelion_engine::EnvVar {
            name: "github.com".into(),
            sensitive: true,
            ..Default::default()
        };
        owner
            .read(app)
            .engine
            .update_settings(|s| s.github_tokens = vec![row])
            .unwrap();
    });
    frame(window, cx, |w, app| w.press(&key(","), app));
    frame(window, cx, |w, app| w.press("/", app));
    frame(window, cx, |w, app| w.input("github token", app));
    frame(window, cx, |w, app| w.press("enter", app));
    frame(window, cx, |w, app| {
        assert!(w.try_find("github-rescan").is_some());
        w.click("github-remove-github.com", app);
    });
    frame(window, cx, |w, app| {
        assert!(w.try_find("github-remove-github.com").is_none());
        let engine = &owner.read(app).engine;
        assert!(engine.github_token_hosts().unwrap().is_empty());
        w.click("github-add-token", app);
    });
    frame(window, cx, |w, app| {
        assert!(
            w.try_find("github-token-save").is_some(),
            "dialog did not open"
        );
        w.click("github-token-save", app);
    });
    // An empty token keeps the dialog and saves nothing.
    frame(window, cx, |w, app| {
        assert!(w.try_find("github-token-save").is_some());
        let engine = &owner.read(app).engine;
        assert!(engine.github_token_hosts().unwrap().is_empty());
    });
}

#[gpui_kit::test]
fn a_login_picked_for_a_host_is_saved(cx: &mut TestAppContext) {
    use perihelion_engine::{GithubHost, GithubStatus, HostLogins};

    let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
    frame(window, cx, |w, app| w.press(&key(","), app));
    frame(window, cx, |w, app| w.press("/", app));
    frame(window, cx, |w, app| w.input("github account", app));
    frame(window, cx, |w, app| w.press("enter", app));
    // A host nobody else's `gh` has, so the choice this test saves signs nothing in.
    let login = |name: &str, active| perihelion_git::GhLogin {
        host: "ui.github.test".into(),
        login: name.into(),
        active,
        ok: true,
        variable: None,
    };
    frame(window, cx, |_, app| {
        let settings = owner.read(app).settings_view.as_ref().unwrap().0.clone();
        let host = GithubHost {
            host: "ui.github.test".into(),
            account: Some("work".into()),
            used: String::new(),
            saved: false,
            logins: vec![login("work", true), login("home", false)],
            choice: HostLogins::default(),
            repositories: Vec::new(),
        };
        let status = GithubStatus {
            hosts: vec![host],
            problem: None,
        };
        settings.update(app, |view, cx| view.show_github(status, cx));
    });
    frame(window, cx, |w, app| {
        w.click("github-default-ui.github.test", app);
    });
    frame(window, cx, |w, app| {
        crate::settings_view::choose_menu_item(w, "home", app)
    });
    frame(window, cx, |_, app| {
        let settings = owner.read(app).engine.settings().unwrap();
        let chosen = &settings.github_logins["ui.github.test"];
        assert_eq!(chosen.account.as_deref(), Some("home"));
    });
}

#[gpui_kit::test]
fn a_source_host_is_switched_off_and_on_in_settings(cx: &mut TestAppContext) {
    use perihelion_git::{HostSignIn, PrHost};

    let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
    frame(window, cx, |w, app| w.press(&key(","), app));
    frame(window, cx, |w, app| w.press("/", app));
    frame(window, cx, |w, app| w.input("forgejo", app));
    frame(window, cx, |w, app| w.press("enter", app));
    frame(window, cx, |_, app| {
        let settings = owner.read(app).settings_view.as_ref().unwrap().0.clone();
        let signed_in = HostSignIn::SignedIn(vec!["ana on codeberg.org".into()]);
        settings.update(app, |view, cx| {
            view.show_source_hosts(vec![(PrHost::Forgejo, signed_in)], cx)
        });
    });
    frame(window, cx, |w, app| {
        w.click("source-host-Forgejo", app);
    });
    frame(window, cx, |w, app| {
        let off = owner.read(app).engine.settings().unwrap().source_hosts_off;
        assert_eq!(off, [PrHost::Forgejo]);
        w.click("source-host-Forgejo", app);
    });
    frame(window, cx, |_, app| {
        let off = owner.read(app).engine.settings().unwrap().source_hosts_off;
        assert!(off.is_empty());
    });
}

#[gpui_kit::test]
fn bitbuckets_server_is_removed_in_settings_and_an_empty_form_saves_nothing(
    cx: &mut TestAppContext,
) {
    use perihelion_engine::BitbucketField;

    let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
    frame(window, cx, |_, app| {
        owner
            .read(app)
            .engine
            .set_bitbucket(&[(BitbucketField::Server, "code.example".into())])
            .unwrap();
    });
    frame(window, cx, |w, app| w.press(&key(","), app));
    frame(window, cx, |w, app| w.press("/", app));
    frame(window, cx, |w, app| w.input("data center", app));
    frame(window, cx, |w, app| w.press("enter", app));
    frame(window, cx, |w, app| {
        w.click("bitbucket-access-set", app);
    });
    frame(window, cx, |w, app| {
        w.click("sign-in-save", app);
    });
    frame(window, cx, |w, app| {
        assert!(w.try_find("sign-in-save").is_some(), "the dialog closed");
        w.click("sign-in-cancel", app);
    });
    frame(window, cx, |w, app| {
        w.click("bitbucket-server-remove", app);
    });
    frame(window, cx, |w, app| {
        let engine = &owner.read(app).engine;
        assert!(engine.bitbucket_saved().unwrap().is_empty());
        assert!(w.try_find("bitbucket-server-remove").is_none());
    });
}

#[gpui_kit::test]
fn a_page_of_every_project_trades_the_links_for_back(cx: &mut TestAppContext) {
    let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
    frame(window, cx, |window, app| {
        owner.update(app, |this, cx| this.open_issues(window, cx));
        window.render_frame(app);
        assert!(owner.read(app).panel == super::Panel::Issues);
        for gone in ["open-settings", "open-pull-requests", "open-issues"] {
            assert!(window.try_find(gone).is_none(), "{gone}");
        }
        assert!(window.try_find("sidebar-back").is_some());
        owner.update(app, |this, cx| this.leave_list_page(window, cx));
        window.render_frame(app);
        assert!(owner.read(app).panel == super::Panel::Chat);
        assert!(window.try_find("open-issues").is_some());
    });
}

#[gpui_kit::test]
fn unpinning_asks_only_when_the_confirmation_is_on(cx: &mut TestAppContext) {
    let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
    let pins = |app: &App| owner.read(app).settings.pinned_threads.len();
    let toggle = |w: &mut Window, app: &mut App| {
        owner.update(app, |view, cx| view.request_toggle_pin(&ids[0], w, cx))
    };
    frame(window, cx, toggle);
    frame(window, cx, toggle);
    frame(window, cx, |_, app| {
        assert_eq!(pins(app), 0, "off by default")
    });

    frame(window, cx, |_, app| {
        owner.update(app, |view, _| {
            view.settings = view
                .engine
                .update_settings(|s| s.confirm_unpin = true)
                .unwrap();
        })
    });
    frame(window, cx, toggle);
    frame(window, cx, toggle);
    frame(window, cx, |w, app| {
        assert!(gpui_kit::component::WindowExt::has_active_dialog(w, app));
        assert_eq!(pins(app), 1, "kept until confirmed");
    });
}

#[gpui_kit::test]
fn another_chat_is_told_of_in_the_app_only_when_asked(cx: &mut TestAppContext) {
    use crate::notifications::NoticeKind;
    let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
    let told = |cx: &mut TestAppContext, chat: usize| {
        frame(window, cx, |_, app| {
            owner.update(app, |view, cx| {
                view.notify_thread(&ids[chat], NoticeKind::Completed, "finished", cx)
            })
        });
        frame(window, cx, |_, app| {
            let view = owner.read(app);
            view.toasts.any(&view.chats_on_screen())
        })
    };
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    frame(window, cx, |w, app| {
        owner.update(app, |view, cx| view.open_thread(&ids[0], w, cx))
    });
    assert!(!told(cx, 1), "off by default");
    frame(window, cx, |_, app| {
        owner.update(app, |view, _| view.settings.in_app_notifications = true)
    });
    assert!(!told(cx, 0), "the chat on screen");
    assert!(told(cx, 1));
    // Opening it reads it.
    frame(window, cx, |w, app| {
        owner.update(app, |view, cx| view.open_thread(&ids[1], w, cx))
    });
    frame(window, cx, |_, app| {
        let view = owner.read(app);
        assert!(!view.toasts.any(&view.chats_on_screen()));
    });
}
