//! Leaving and reopening the Welcome page while it works.

use super::*;
use gpui_kit::{TestAppContext, base::Root, size};

#[gpui_kit::test]
fn a_page_with_an_install_on_it_is_kept_until_the_install_ends(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    // Keeps the page from opening by itself, with probes of this computer.
    engine.complete_onboarding().unwrap();
    cx.update(gpui_kit::init);
    let mut workspace = None;
    let window = cx.open_window(size(px(810.), px(660.)), |window, cx| {
        let view = cx.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    // Opens the page, or takes it up again; returns which view it is.
    let open = |cx: &mut TestAppContext| {
        cx.update_window(window.into(), |_, window, app| {
            workspace.update(app, |this, cx| {
                this.open_onboarding(window, cx);
                this.onboarding.as_ref().unwrap().0.clone()
            })
        })
        .unwrap()
    };
    let leave = |cx: &mut TestAppContext, view: &Entity<OnboardingView>| {
        cx.update(|app| view.update(app, |_, cx| cx.emit(OnboardingEvent::Finish)));
    };

    let first = cx
        .update_window(window.into(), |_, window, app| {
            workspace.update(app, |this, cx| {
                this.open_onboarding(window, cx);
                let view = this.onboarding.as_ref().unwrap().0.clone();
                view.update(cx, |view, cx| view.fake_install(cx));
                view
            })
        })
        .unwrap();
    leave(cx, &first);
    cx.update(|app| assert!(workspace.read(app).onboarding.is_some()));
    assert_eq!(open(cx).entity_id(), first.entity_id());

    cx.run_until_parked();
    leave(cx, &first);
    cx.update(|app| assert!(workspace.read(app).onboarding.is_none()));
    assert_ne!(open(cx).entity_id(), first.entity_id());
}

/// Installs Codex from the Welcome page, with a real sign-in panel and a
/// program that only waits in place of its CLI, leaving as `leave` says
/// before the install ends. Returns whether a sign-in then started, whether a
/// dialog opened, and the agent whose row is open.
#[cfg(unix)]
fn install_then(
    cx: &mut TestAppContext,
    leave: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
) -> (bool, bool, Option<String>) {
    use gpui_kit::component::WindowExt as _;
    use std::os::unix::fs::PermissionsExt as _;

    // The sign-in terminal waits for its program on a thread of its own.
    cx.executor().allow_parking();
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    engine.complete_onboarding().unwrap();
    let cli = data.path().join("codex");
    std::fs::write(&cli, "#!/bin/sh\nsleep 30\n").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut workspace = None;
    let window = cx.open_window(size(px(810.), px(660.)), |window, cx| {
        let view = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
        workspace = Some(view.clone());
        Root::new(view, window, cx)
    });
    let workspace = workspace.unwrap();
    let (page, panel) = cx
        .update_window(window.into(), |_, window, app| {
            workspace.update(app, |this, cx| {
                this.open_onboarding(window, cx);
                let page = this.onboarding.as_ref().unwrap().0.clone();
                let panel = page.update(cx, |page, cx| page.fake_set_up("codex", window, cx));
                (page, panel)
            })
        })
        .unwrap();
    cx.update_window(window.into(), |_, window, app| {
        workspace.update(app, |this, cx| {
            leave(this, window, cx);
            cx.notify();
        })
    })
    .unwrap();
    // The install ends, then the probe answers.
    cx.run_until_parked();
    cx.update(|app| {
        panel.update(app, |panel, cx| {
            panel.test_probed_signed_out("codex", cli.clone(), cx)
        })
    });
    cx.run_until_parked();
    let dialog = cx
        .update_window(window.into(), |_, window, app| {
            let dialog = window.has_active_dialog(app);
            // Ends the sign-in with its window.
            window.remove_window();
            dialog
        })
        .unwrap_or(false);
    cx.update(|app| {
        let open = page.read(app).test_open_row().map(str::to_owned);
        (panel.read(app).test_signing_in(), dialog, open)
    })
}

#[cfg(unix)]
#[gpui_kit::test]
fn an_install_signs_in_only_while_welcome_is_on_screen(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (signing_in, _, open) = install_then(cx, |_, _, _| {});
    assert!(signing_in, "staying leads on to the sign-in");
    assert_eq!(open.as_deref(), Some("codex"));
    // Skip, then Settings, another panel and a chat.
    for way in [
        None,
        Some(Panel::Settings),
        Some(Panel::Usage),
        Some(Panel::Chat),
    ] {
        let (signing_in, dialog, open) = install_then(cx, |this, _, cx| match way {
            Some(panel) => this.panel = panel,
            None => {
                let page = this.onboarding.as_ref().unwrap().0.clone();
                page.update(cx, |_, cx| cx.emit(OnboardingEvent::Finish));
            }
        });
        assert_eq!((signing_in, dialog, open), (false, false, None));
    }
    let (signing_in, ..) = install_then(cx, |_, window, _| window.remove_window());
    assert!(!signing_in, "a closed window starts nothing");
}
