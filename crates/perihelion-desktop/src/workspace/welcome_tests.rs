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
