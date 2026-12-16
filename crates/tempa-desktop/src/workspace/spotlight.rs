//! Spotlight from the chat header: show a worktree chat's work in the
//! project folder, refresh it, or take it back out.

use tempa_engine::Spotlight;

use super::*;

/// What the user asked the spotlight to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpotlightAction {
    Start,
    Refresh,
    End,
}

/// The notice after a spotlight action succeeded.
pub(super) fn spotlight_notice(action: SpotlightAction, spot: Option<&Spotlight>) -> String {
    let files = spot.map_or(0, |spot| spot.files);
    let shown = match files {
        0 => "no changed files yet".to_owned(),
        1 => "1 changed file".to_owned(),
        n => format!("{n} changed files"),
    };
    match action {
        SpotlightAction::Start => format!(
            "Spotlight on: the project folder now shows this chat's work ({shown}). End it before committing there."
        ),
        SpotlightAction::Refresh => format!("Spotlight refreshed ({shown})."),
        SpotlightAction::End => "Spotlight ended. The project folder is back as it was.".into(),
    }
}

/// The spotlight buttons for the chat header, or `None` for a chat that
/// works in the project folder.
pub(super) fn spotlight_buttons(
    open: &OpenThread,
    cx: &mut Context<Workspace>,
) -> Option<AnyElement> {
    open.thread.worktree_path.as_ref()?;
    let lit = open
        .spotlight
        .as_ref()
        .is_some_and(|spot| spot.thread_id == open.thread.id);
    let owner = cx.entity().downgrade();
    let button = |id: &'static str, label: &'static str, tooltip: &'static str, action| {
        let owner = owner.clone();
        Button::new(id)
            .ghost()
            .xsmall()
            .label(label)
            .tooltip(tooltip)
            .on_click(move |_, _, cx| {
                let _ = owner.update(cx, |this, cx| this.run_spotlight(action, cx));
            })
    };
    let row = if lit {
        h_flex()
            .gap_1()
            .child(
                button(
                    "spotlight-refresh",
                    "Refresh spotlight",
                    "Show this chat's latest work in the project folder.",
                    SpotlightAction::Refresh,
                )
                .icon(IconName::RefreshCw),
            )
            .child(button(
                "spotlight-end",
                "End spotlight",
                "Put the project folder back as it was.",
                SpotlightAction::End,
            ))
    } else {
        h_flex().child(
            button(
                "spotlight-start",
                "Spotlight",
                "Show this chat's work in the project folder, so apps you run from there see it. The project folder must have no uncommitted changes.",
                SpotlightAction::Start,
            )
            .icon(IconName::Eye),
        )
    };
    Some(row.into_any_element())
}

impl Workspace {
    /// Starts, refreshes or ends the spotlight for the open chat's project.
    pub(super) fn run_spotlight(&mut self, action: SpotlightAction, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            return;
        };
        let thread_id = open.thread.id.clone();
        let project_id = open.project.id.clone();
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    match action {
                        SpotlightAction::Start => engine.start_spotlight(&thread_id).map(Some),
                        SpotlightAction::Refresh => engine.refresh_spotlight(&project_id),
                        SpotlightAction::End => engine.end_spotlight(&project_id).map(|()| None),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(spot) => {
                        this.notice = Some(spotlight_notice(action, spot.as_ref()).into());
                        if let Some(open) = &mut this.open {
                            open.spotlight = spot;
                        }
                    }
                    Err(error) => this.fail(
                        match action {
                            SpotlightAction::Start => "Couldn't spotlight this chat",
                            SpotlightAction::Refresh => "Couldn't refresh the spotlight",
                            SpotlightAction::End => "Couldn't end the spotlight",
                        },
                        error,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotlight_notices_count_files() {
        let spot = |files| Spotlight {
            thread_id: ThreadId::from("t"),
            files,
        };
        assert!(
            spotlight_notice(SpotlightAction::Start, Some(&spot(1))).contains("1 changed file)")
        );
        assert!(
            spotlight_notice(SpotlightAction::Refresh, Some(&spot(4))).contains("4 changed files")
        );
        assert!(
            spotlight_notice(SpotlightAction::Start, Some(&spot(0))).contains("no changed files")
        );
        assert!(spotlight_notice(SpotlightAction::End, None).contains("back as it was"));
    }
}
