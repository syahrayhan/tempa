//! "Show where X is used" in the theme editor, after T3 Code's
//! `themeInspector.ts`. GPUI cannot tell which parts were painted with a
//! colour, so the colour blinks in the live preview instead.

use std::time::Duration;

use gpui_kit::{Context, Window};
use perihelion_engine::{ThemeColors, update_theme_color};

use super::SettingsView;
use crate::theme;

/// T3's probe colour, and the one for a role that already is it.
const PROBES: [&str; 2] = ["#01fea7", "#fe01a7"];
const BLINK: Duration = Duration::from_millis(500);

/// `colors` with `role`, and what follows it in the editor, in a probe colour.
fn probed(colors: &ThemeColors, dark: bool, role: &str, advanced: bool) -> ThemeColors {
    let mut out = colors.clone();
    let was = colors.get(role);
    let probe = PROBES[usize::from(was.is_some_and(|was| was == PROBES[0]))];
    if advanced {
        update_theme_color(&mut out, dark, role, probe);
    } else {
        // The simple editor's two colours: whatever has the same one.
        for value in out.values_mut().filter(|value| Some(&**value) == was) {
            *value = probe.to_owned();
        }
    }
    out
}

/// Whether any of Perihelion's own parts change with `role`.
pub(super) fn is_drawn(colors: &ThemeColors, dark: bool, role: &str, advanced: bool) -> bool {
    theme::draws_differently(colors, &probed(colors, dark, role, advanced), dark)
}

impl SettingsView {
    /// Starts or stops blinking the parts drawn with `role`.
    pub(super) fn toggle_usage(
        &mut self,
        role: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = &mut self.appearance.editor else {
            return;
        };
        if editor.shown.take().is_some_and(|(shown, _)| shown == role) {
            theme::preview(&editor.draft, editor.dark, window, cx);
            cx.notify();
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut on = true;
            while this
                .update_in(cx, |this, window, cx| this.show_usage(on, window, cx))
                .is_ok()
            {
                cx.background_executor().timer(BLINK).await;
                // Reduced motion holds the colour instead.
                on = !on || cx.update(|_, cx| cx.reduce_motion()).unwrap_or(true);
            }
        });
        editor.shown = Some((role, task));
        cx.notify();
    }

    /// Previews the draft, with the shown role in the probe colour when `on`.
    fn show_usage(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.appearance.editor else {
            return;
        };
        let Some((role, _)) = &editor.shown else {
            return;
        };
        let (role, dark, advanced) = (*role, editor.dark, editor.advanced);
        let mut draft = editor.draft.clone();
        let colors = if dark {
            &mut draft.dark
        } else {
            &mut draft.light
        };
        if on && let Some(colors) = colors {
            *colors = probed(colors, dark, role, advanced);
        }
        theme::preview(&draft, dark, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        AppContext as _, TestAppContext, base::Root, px, size, test::TestWindowExt as _,
    };
    use perihelion_engine::{Engine, default_theme_colors};

    #[test]
    fn only_colours_perihelion_draws_with_are_offered() {
        let colors = default_theme_colors(true);
        for role in [
            "canvas",
            "accent",
            "text",
            "sidebar",
            "sidebarControlSurface",
        ] {
            let drawn = is_drawn(&colors, true, role, true);
            assert_eq!(drawn, role != "sidebarControlSurface", "{role}");
        }
        // A role that already is the probe colour still changes.
        let mut own = colors.clone();
        own.insert("canvas".into(), PROBES[0].into());
        assert!(is_drawn(&own, true, "canvas", true));
        assert!(is_drawn(&colors, true, "canvas", false));
    }

    #[gpui_kit::test]
    fn switching_the_editor_over_stops_the_blinking(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(size(px(1200.), px(2000.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        let click = |cx: &mut TestAppContext, id: &'static str| {
            cx.update_window(handle.into(), |_, window, app| {
                window.render_frame(app);
                window.click(id, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        click(cx, "tab-Appearance");
        click(cx, "theme-create");
        cx.update_window(handle.into(), |_, window, app| {
            view.update(app, |view, cx| view.toggle_usage("canvas", window, cx));
        })
        .unwrap();
        view.read_with(cx, |view, _| {
            assert!(view.appearance.editor.as_ref().unwrap().shown.is_some());
        });
        click(cx, "theme-editor-advanced");
        view.read_with(cx, |view, _| {
            let editor = view.appearance.editor.as_ref().unwrap();
            assert!(editor.advanced && editor.shown.is_none());
        });
    }
}
