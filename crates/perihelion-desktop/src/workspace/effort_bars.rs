//! The effort in the composer as rising bars, for those who pick them over the word.

use super::*;
use gpui_kit::base::TestSupportExt as _;

/// Levels that keep their name: above the scale, or left to the agent.
const NAMED: [&str; 7] = [
    "ultracode",
    "max",
    "default",
    "auto",
    "t3:default",
    "ultra",
    "persistent",
];
const OFF: [&str; 2] = ["off", "none"];
/// More bars no longer fit the height in whole pixels.
const MOST: usize = 7;
const HEIGHT: usize = 12;

/// `(bars, filled)` for `current` among `values`; none when the word says it better.
pub(super) fn levels(values: &[(String, String)], current: &str) -> Option<(usize, usize)> {
    let named = |value: &str| NAMED.iter().any(|name| name.eq_ignore_ascii_case(value));
    let off = |value: &str| OFF.iter().any(|name| name.eq_ignore_ascii_case(value));
    let mut listed: Vec<&str> = (values.iter())
        .map(|(value, _)| value.as_str())
        .filter(|value| !named(value))
        .collect();
    if !(2..=MOST).contains(&listed.len()) {
        return None;
    }
    // An off level listed last marks a list that runs from high to low.
    if listed.last().is_some_and(|value| off(value)) {
        listed.reverse();
    }
    let at = listed.iter().position(|value| *value == current)?;
    Some(if off(listed[0]) {
        (listed.len() - 1, at)
    } else {
        (listed.len(), at + 1)
    })
}

pub(super) fn render((bars, filled): (usize, usize), cx: &App) -> impl IntoElement {
    let step = ((HEIGHT as f32 / 2. / (bars.max(2) - 1) as f32).round() as usize).max(1);
    let color = cx.theme().muted_foreground;
    h_flex()
        .id("composer-effort-bars")
        .test_support()
        .flex_none()
        .h(px(HEIGHT as f32))
        .items_end()
        .gap(px(2.))
        .children((0..bars).map(|bar| {
            div()
                .w(px(2.))
                .h(px((HEIGHT - (bars - 1 - bar) * step) as f32))
                .bg(if bar < filled {
                    color
                } else {
                    color.opacity(0.4)
                })
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, test::TestWindowExt as _};

    fn values(names: &[&str]) -> Vec<(String, String)> {
        names.iter().map(|&n| (n.into(), n.into())).collect()
    }

    #[test]
    fn bars_count_the_ordinary_levels_and_named_ones_keep_their_word() {
        let claude = values(&["default", "low", "medium", "high", "max"]);
        assert_eq!(levels(&claude, "low"), Some((3, 1)));
        assert_eq!(levels(&claude, "high"), Some((3, 3)));
        assert_eq!(levels(&claude, "max"), None);
        assert_eq!(levels(&claude, "default"), None);
        assert_eq!(
            levels(&values(&["high", "low", "off"]), "off"),
            Some((2, 0))
        );
        assert_eq!(
            levels(&values(&["high", "low", "off"]), "high"),
            Some((2, 2))
        );
        assert_eq!(levels(&values(&["only"]), "only"), None);
    }

    #[gpui_kit::test]
    fn the_composer_shows_bars_only_when_picked(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(work.path()).unwrap();
        engine
            .create_thread(&project.id, "Effort", Isolation::ProjectRoot)
            .unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(1400.), px(780.)), |w, app| {
            let ws = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            view = Some(ws.clone());
            Root::new(ws, w, app)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, w, app| {
            view.update(app, |ws, cx| {
                for agent in &mut ws.agents {
                    agent.available = true;
                }
                let codex = ws.agents.iter().position(|a| a.provider == "codex");
                ws.agent_ix = codex.unwrap();
                ws.blocked_named_scope = None;
                cx.notify();
            });
            w.render_frame(app);
            assert!(w.try_find("composer-effort-bars").is_none());
            view.update(app, |ws, cx| {
                ws.settings.effort_bars = true;
                cx.notify();
            });
            w.render_frame(app);
            assert!(w.try_find("composer-effort-bars").is_some());
        })
        .unwrap();
    }
}
