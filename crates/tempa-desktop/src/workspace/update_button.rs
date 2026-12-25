//! The sidebar's update button: there while an agent CLI or Tempa is behind,
//! as T3 Code's. Hovering says what; a click updates the agents.

use gpui_kit::component::{IconName, Sizable as _, button::ButtonVariants as _, spinner::Spinner};
use gpui_kit::{AnyElement, Context, IntoElement as _, ParentElement as _, Styled as _};

use crate::motion::Button;
use crate::updates::{self, Run, Updates, provider_name};

use super::Workspace;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Click {
    /// Updates run or wait, or only Settings can help.
    Show,
    UpdateAll,
    Download,
}

struct Pill {
    label: &'static str,
    /// One line for each thing that is behind.
    lines: Vec<String>,
    click: Click,
    failed: bool,
    /// The release page, when Tempa itself is behind.
    page: Option<String>,
}

/// What the button says for the current state; `None` hides it.
fn pill(updates: &Updates, app_on: bool) -> Option<Pill> {
    let agents = updates.pending();
    let app = updates.app.release.as_ref().filter(|_| app_on);
    if agents.is_empty() && app.is_none() {
        return None;
    }
    let mut lines: Vec<String> = agents
        .iter()
        .map(|(vendor, agent)| {
            let name = provider_name(*vendor);
            match &agent.run {
                Run::Running(line) if !line.is_empty() => format!("Updating {name}: {line}"),
                Run::Running(_) => format!("Updating {name}"),
                Run::Queued => format!("{name}: waiting"),
                Run::Failed(failure) => format!("{name}: {}", failure.message),
                Run::Idle | Run::Updated => {
                    let check = agent.check.as_ref().map(|(_, c)| c);
                    let versions = check
                        .and_then(|c| Some((c.installed.as_ref()?, c.release.as_ref()?)))
                        .map(|(from, to)| format!("{name} {from} → {to}"))
                        .unwrap_or_else(|| name.to_owned());
                    if agent.updatable() {
                        versions
                    } else {
                        format!("{versions}: update it yourself")
                    }
                }
            }
        })
        .collect();
    if let Some(release) = app {
        lines.push(format!("Tempa {}: download", release.version));
    }
    let busy = agents.iter().any(|(_, a)| a.busy());
    let click = if busy {
        Click::Show
    } else if agents.iter().any(|(_, a)| a.updatable()) {
        Click::UpdateAll
    } else if app.is_some() {
        Click::Download
    } else {
        Click::Show
    };
    Some(Pill {
        label: if busy { "Updating…" } else { "Update" },
        lines,
        click,
        failed: agents.iter().any(|(_, a)| matches!(a.run, Run::Failed(_))),
        page: app.map(|release| release.url.clone()),
    })
}

impl Workspace {
    /// Redraws the sidebar as checks and updates move on.
    pub(super) fn watch_updates(&self, cx: &mut Context<Self>) {
        let updates = updates::shared(&self.engine, cx);
        cx.observe(&updates, |_, _, cx| cx.notify()).detach();
    }

    pub(super) fn update_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let updates = updates::shared(&self.engine, cx);
        let pill = pill(updates.read(cx), self.settings.check_app_updates)?;
        let summary = pill.lines.join("\n");
        let (click, page) = (pill.click, pill.page);
        let button = Button::new("sidebar-update")
            .small()
            .label(pill.label)
            .accessibility_label(format!("{} {}", pill.label, pill.lines.join(", ")))
            .tooltip(summary);
        let button = if pill.failed {
            button.outline().icon(IconName::TriangleAlert)
        } else {
            button.primary()
        };
        Some(
            gpui_kit::component::h_flex()
                .ml_auto()
                .gap_1()
                .items_center()
                .children((pill.label != "Update").then(|| Spinner::new().xsmall()))
                .child(button.on_click(cx.listener(move |this, _, window, cx| {
                    match click {
                        Click::UpdateAll => updates::shared(&this.engine, cx)
                            .update(cx, |updates, cx| updates.update_all(cx)),
                        Click::Download => {
                            if let Some(page) = &page {
                                cx.open_url(page);
                            }
                        }
                        Click::Show => this.open_provider_setup(window, cx),
                    }
                })))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updates::tests::fake;
    use gpui_kit::TestAppContext;
    use std::sync::{Arc, Mutex, atomic::AtomicBool};
    use tempa_acp::provider_release::Vendor;

    #[gpui_kit::test]
    fn the_button_follows_what_is_behind(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().expect("tempdir");
        let engine = tempa_engine::Engine::open(data.path()).expect("engine");
        let updates = cx.update(|cx| updates::shared(&engine, cx));
        let works = Arc::new(AtomicBool::new(false));
        let tools = fake(works.clone(), Arc::new(Mutex::new(Vec::new())));
        updates.update(cx, |this, cx| {
            assert!(pill(this, true).is_none());
            this.tools = tools;
            this.check(Vendor::Codex, true, cx);
        });
        cx.run_until_parked();
        updates.update(cx, |this, cx| {
            let shown = pill(this, true).expect("behind");
            assert_eq!(shown.click, Click::UpdateAll);
            assert_eq!(shown.lines, ["Codex 1.0.0 → 2.0.0"]);
            this.update_all(cx);
            assert_eq!(pill(this, true).expect("running").click, Click::Show);
        });
        cx.run_until_parked();
        updates.update(cx, |this, cx| {
            assert!(pill(this, true).expect("failed").failed);
            works.store(true, std::sync::atomic::Ordering::SeqCst);
            this.update_all(cx);
        });
        cx.run_until_parked();
        updates.read_with(cx, |this, _| assert!(pill(this, true).is_none()));
    }
}
