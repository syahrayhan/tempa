//! Presentation for the plain project and thread commands, shared by their
//! right-click and ellipsis menus. The popup, item selection, focus, and
//! hit testing all stay in Kit. Use native items for shortcuts or danger styling.
use crate::motion::FadeIn as _;
use gpui_kit::{
    ParentElement as _, SharedString, Styled as _, component::menu::PopupMenuItem, div,
};

pub(in crate::workspace) fn command(label: impl Into<SharedString>) -> PopupMenuItem {
    let label = label.into();
    let name = label.clone();
    PopupMenuItem::element(move |_, _| {
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .child(label.clone())
            // Scoped by Kit's item id. Hovering or navigating within the
            // menu does not restart it. Hit targets and focus never move.
            .reveal("command-label-entrance")
    })
    .accessibility_label(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement, Render,
        TestAppContext, Window,
        component::menu::ContextMenuExt as _,
        px, size,
        test::{TestSupportExt as _, TestWindowExt as _},
    };
    use std::{cell::Cell, rc::Rc};

    struct Fixture {
        focus: FocusHandle,
        calls: Rc<Cell<usize>>,
    }

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let calls = self.calls.clone();
            div().size_full().child(
                div()
                    .id("trigger")
                    .test_support()
                    .w(px(90.))
                    .h(px(28.))
                    .track_focus(&self.focus)
                    .context_menu(move |menu, window, cx| {
                        let calls = calls.clone();
                        menu.item(
                            command("Pin thread")
                                .on_click(move |_, _, _| calls.set(calls.get() + 1)),
                        )
                        .submenu("More", window, cx, |menu, _, _| {
                            menu.item(command("Nested command"))
                        })
                    }),
            )
        }
    }

    #[gpui_kit::test]
    fn context_menu_commands_keep_native_pointer_keyboard_and_focus(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let calls = Rc::new(Cell::new(0));
        let frame = cx.open_window(size(px(640.), px(400.)), |window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Fixture {
                focus,
                calls: calls.clone(),
            }
        });
        let mut normal = None;
        for reduced in [false, true] {
            cx.update_window(frame.into(), |_, w, app| {
                app.set_reduce_motion(reduced);
                w.render_frame(app);
                w.right_click("trigger", app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(frame.into(), |_, w, app| {
                w.render_frame(app);
                let mut menu = w.within("popup-menu");
                let first = menu.find_by_label("Pin thread").bounds();
                if let Some(normal) = normal {
                    assert_eq!(first, normal, "Reduce Motion does not change hit targets");
                } else {
                    normal = Some(first);
                }
                let before = calls.get();
                menu.click(0usize, app);
                assert_eq!(calls.get(), before + 1, "immediate single activation");
            })
            .unwrap();
            cx.run_until_parked();
            cx.simulate_keystrokes(frame.into(), "shift-f10");
            cx.run_until_parked();
            cx.simulate_keystrokes(frame.into(), "down down right");
            cx.update_window(frame.into(), |_, w, app| {
                w.render_frame(app);
                let sub = w.within("submenu");
                assert_eq!(sub.find("popup-menu").focused(), Some(true));
                assert_eq!(sub.find_by_label("Nested command").selected(), Some(true));
            })
            .unwrap();
            cx.simulate_keystrokes(frame.into(), "left escape");
            cx.run_until_parked();
            cx.update_window(frame.into(), |_, w, app| {
                w.render_frame(app);
                assert!(w.try_find("popup-menu").is_none());
                assert_eq!(w.find("trigger").focused(), Some(true));
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn context_menu_opens_from_a_real_workspace_row(cx: &mut TestAppContext) {
        use crate::workspace::Workspace;
        use gpui_kit::base::Root;
        use perihelion_engine::{Engine, Isolation};

        let data = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(dir.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Menu fixture", Isolation::ProjectRoot)
            .unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&perihelion_acp::SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut settings = engine.settings().unwrap();
        settings.project_folders = true;
        engine.save_settings(&settings).unwrap();
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, cx| {
            let workspace = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            Root::new(workspace, window, cx)
        });
        cx.run_until_parked();
        let row = SharedString::from(format!("thread-{}", thread.id));
        cx.update_window(frame.into(), |_, w, app| w.right_click(row, app))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, w, app| {
            w.render_frame(app);
            let mut menu = w.within("popup-menu");
            assert!(menu.find_by_label("Pin thread").visible());
            menu.click(0usize, app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, w, app| {
            w.render_frame(app);
            assert!(w.try_find("popup-menu").is_none());
            assert!(
                w.find(SharedString::from(format!("pinned-{}", thread.id)))
                    .visible()
            );
            app.set_reduce_motion(true);
            w.right_click(
                SharedString::from(format!("project-toggle-{}", project.id)),
                app,
            );
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, w, app| {
            w.render_frame(app);
            assert!(
                w.within("popup-menu")
                    .find_by_label("New chat (Worktree)")
                    .visible()
            );
        })
        .unwrap();
    }
}
