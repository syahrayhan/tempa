//! Settings → Tools → Always allowed tools: what "Always allow in this project"
//! kept, with a way to take each back.

use super::*;
use perihelion_engine::{ApprovedTracker, TrackerAccount};

impl SettingsView {
    pub(super) fn render_tool_approvals(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let muted = look.muted;
        let kept = self.engine.tool_approvals();
        let projects = self.engine.projects().unwrap_or_default();
        let accounts = self.engine.tracker_accounts().unwrap_or_default();
        let reset = Button::new("reset-tool-approvals")
            .ghost()
            .small()
            .label("Reset all")
            .on_click(cx.listener(|this, _, _, cx| {
                let done = this.engine.reset_tool_approvals();
                this.tool_approval_changed(done, cx);
            }))
            .into_any_element();
        let has_some = kept.as_ref().map_or(true, |kept| !kept.is_empty());
        let rows: Vec<AnyElement> = kept
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(ix, approval)| {
                let project = projects
                    .iter()
                    .find(|p| p.id == approval.project_id)
                    .map_or("Removed project", |p| p.name.as_str());
                let repository = approval.repository.as_deref().map(|r| format!(" · {r}"));
                let tracked = approval.tracker.as_ref().map(|t| tracked(t, &accounts));
                let described = format!(
                    "{project} · {}{}{}",
                    approval.provider,
                    repository.unwrap_or_default(),
                    tracked.unwrap_or_default()
                );
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_3()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(approval.tool.clone()))
                            .child(div().text_xs().text_color(muted).child(described.clone())),
                    )
                    .child(
                        Button::new(("revoke-tool-approval", ix))
                            .accessibility_label(format!(
                                "Revoke {} for {described}",
                                approval.tool
                            ))
                            .ghost()
                            .small()
                            .label("Revoke")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let done = this.engine.revoke_tool_approval(&approval);
                                this.tool_approval_changed(done, cx);
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        let body = if rows.is_empty() {
            div()
                .p_4()
                .rounded(look.radius)
                .border_1()
                .border_color(look.border)
                .bg(look.surface)
                .text_xs()
                .text_color(muted)
                .child(if has_some {
                    "The saved approvals can't be read, so agents ask every time."
                } else {
                    "Nothing is always allowed. An approval card for one of Perihelion's own tools offers it, per project and provider."
                })
                .into_any_element()
        } else {
            card(look, rows)
        };
        section_with_action(
            look,
            Group::ToolApprovals.title(),
            has_some.then_some(reset),
            body,
        )
    }

    fn tool_approval_changed(
        &mut self,
        done: perihelion_engine::Result<()>,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = done {
            self.status = Some(format!("Couldn't change the approvals: {error}").into());
        }
        cx.notify();
    }
}

/// The teams or projects an approval covers, as "Linear ENG, OPS".
fn tracked(tracker: &ApprovedTracker, accounts: &[TrackerAccount]) -> String {
    let account = accounts.iter().find(|a| a.id == tracker.account);
    let service = account.map_or("Removed tracker", |a| a.kind.name());
    format!(
        " · {service} {} ({})",
        tracker.scopes.join(", "),
        tracker.site
    )
}

#[cfg(test)]
mod ui_tests {
    use super::*;
    use gpui_kit::{base::Root, test::TestWindowExt as _};

    #[test]
    fn a_row_names_the_team_it_covers() {
        let tracker = ApprovedTracker {
            account: "gone".into(),
            site: "acme".into(),
            scopes: vec!["ENG".into(), "OPS".into()],
        };
        assert_eq!(tracked(&tracker, &[]), " · Removed tracker ENG, OPS (acme)");
    }

    #[gpui_kit::test]
    fn kept_approvals_can_be_revoked_and_reset(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(dir.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "t", perihelion_engine::Isolation::ProjectRoot)
            .unwrap()
            .id;
        for tool in ["list_chats", "read_chat", "search_chats"] {
            engine.approve_tool(&chat, "codex", tool).unwrap();
        }
        cx.update(gpui_kit::init);
        let mut owner = None;
        let handle = cx.open_window(gpui_kit::size(px(1100.), px(1600.)), |window, app| {
            let view = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            owner.update(app, |view, cx| {
                view.select_tab(SettingsTab::Tools, window, cx)
            });
            window.render_frame(app);
            window.click(("revoke-tool-approval", 0usize), app);
            assert_eq!(engine.tool_approvals().unwrap().len(), 2);
            window.render_frame(app);
            window.click("reset-tool-approvals", app);
            assert!(engine.tool_approvals().unwrap().is_empty());
        })
        .unwrap();
    }
}
