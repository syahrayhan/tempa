//! Importing an agent's own earlier sessions, such as ones started in its
//! CLI, as chats. The picker sits in the sidebar while it is open.

use perihelion_engine::ImportableSession;

use super::*;

/// The open import picker.
pub(super) struct ImportPicker {
    project_id: ProjectId,
    project_name: String,
    agent: AgentChoice,
    /// `None` while the agent is still answering.
    sessions: Option<Vec<ImportableSession>>,
}

/// The second line of a session row: when it last changed, as the agent
/// reported it (date only), or its id.
pub(super) fn session_detail(session: &ImportableSession) -> String {
    let when = session
        .info
        .updated_at
        .as_deref()
        .map(|at| at.split('T').next().unwrap_or(at).to_string());
    let mut detail = match when {
        Some(when) => format!("Updated {when}"),
        None => session.info.session_id.clone(),
    };
    if session.imported {
        detail.push_str(" \u{b7} already imported");
    }
    detail
}

impl Workspace {
    /// Asks an agent (the one `query` names, or the selected one) for the
    /// sessions it kept in `project_id` and opens the picker.
    pub(super) fn start_import(
        &mut self,
        project_id: &ProjectId,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = query.trim();
        // The project need not be the open one.
        let agents = self.agents_for(project_id);
        let off = self.engine.providers_off(project_id).unwrap_or_default();
        let on = |agent: &&AgentChoice| !off.contains(&agent.provider);
        let agent = if query.is_empty() {
            (self.agents.get(self.agent_ix))
                .map(AgentChoice::provider_scope)
                .and_then(|scope| agents.iter().find(|a| a.provider_scope() == scope))
                .filter(|agent| on(agent) && agent.enabled)
                .cloned()
        } else {
            let choices: Vec<(String, String)> = agents
                .iter()
                .filter(|agent| can_compare(agent) && on(agent))
                .map(|agent| (agent.id.clone(), agent.label.to_string()))
                .collect();
            pick_by_name(&choices, query)
                .and_then(|id| agents.iter().find(|agent| agent.id == id).cloned())
        };
        let Some(agent) = agent else {
            self.notice = Some(format!("No usable agent matches \"{query}\".").into());
            cx.notify();
            return;
        };
        let project_name = self
            .projects
            .iter()
            .find(|entry| entry.project.id == *project_id)
            .map(|entry| entry.project.name.clone())
            .unwrap_or_default();
        self.importer = Some(ImportPicker {
            project_id: project_id.clone(),
            project_name,
            agent: agent.clone(),
            sessions: None,
        });
        cx.notify();
        let engine = self.engine.clone();
        let project_id = project_id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let lookup = agent.clone();
            let lookup_project = project_id.clone();
            let result = cx
                .background_spawn(
                    async move { engine.importable_sessions(&lookup_project, &lookup) },
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                let still_open = this.importer.as_ref().is_some_and(|picker| {
                    picker.project_id == project_id
                        && picker.agent.provider_scope() == agent.provider_scope()
                });
                if !still_open {
                    return;
                }
                match result {
                    Ok(sessions) if sessions.is_empty() => {
                        this.importer = None;
                        this.notice = Some(
                            format!("{} has no earlier sessions in this project.", agent.label)
                                .into(),
                        );
                    }
                    Ok(sessions) => {
                        if let Some(picker) = &mut this.importer {
                            picker.sessions = Some(sessions);
                        }
                    }
                    Err(error) => {
                        this.importer = None;
                        this.fail("Couldn't list the agent's sessions", error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Imports the picker's session at `ix` as a chat, opens it and selects
    /// its agent, so the next message continues that session.
    fn import_one(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.importer else { return };
        let Some(session) = picker.sessions.as_ref().and_then(|s| s.get(ix)).cloned() else {
            return;
        };
        if session.imported {
            return;
        }
        let agent = picker.agent.clone();
        let project_id = picker.project_id.clone();
        match self.engine.import_session(&project_id, &agent, &session) {
            Ok(thread) => {
                if let Some(sessions) = self.importer.as_mut().and_then(|p| p.sessions.as_mut())
                    && let Some(row) = sessions.get_mut(ix)
                {
                    row.imported = true;
                }
                if let Some(agent_ix) = self.agents.iter().position(|a| a.id == agent.id) {
                    self.select_agent(agent_ix, cx);
                }
                self.reload_projects();
                self.open_thread(&thread.id, window, cx);
                self.notice = Some(
                    format!(
                        "Imported. Your next message continues this {} session.",
                        agent.label
                    )
                    .into(),
                );
            }
            Err(error) => self.fail("Couldn't import the session", error),
        }
        cx.notify();
    }

    /// The picker as sidebar rows, when it is open.
    pub(super) fn render_import(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.importer.as_ref()?;
        let palette = theme::palette(cx);
        let heading = format!(
            "{} sessions \u{b7} {}",
            picker.agent.label, picker.project_name
        );
        let mut list = v_flex().gap_0p5();
        match &picker.sessions {
            None => {
                list = list.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(palette.sidebar_secondary)
                        .child(format!("Asking {} for its sessions…", picker.agent.label)),
                );
            }
            Some(sessions) => {
                for (ix, session) in sessions.iter().enumerate() {
                    let title = session.thread_title(&picker.agent.label);
                    let imported = session.imported;
                    list = list.child(
                        v_flex()
                            .id(("import-session", ix))
                            .px_2()
                            .py_1()
                            .rounded(cx.theme().radius)
                            .when(imported, |this| this.opacity(0.55))
                            .when(!imported, |this| {
                                this.cursor_pointer()
                                    .hover(|style| style.bg(palette.row_hover))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.import_one(ix, window, cx)
                                    }))
                            })
                            .child(div().text_sm().truncate().child(title))
                            .child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .text_color(palette.sidebar_secondary)
                                    .child(session_detail(session)),
                            ),
                    );
                }
            }
        }
        Some(
            v_flex()
                .mt_2()
                .mx_1()
                .p_1()
                .gap_1()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    h_flex()
                        .pl_1()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_medium()
                                .text_color(palette.sidebar_muted)
                                .child(heading),
                        )
                        .child(
                            Button::new("import-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .tooltip("Close")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.importer = None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(list)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_acp::AgentSessionInfo;

    #[test]
    fn session_detail_shows_the_date_or_the_id() {
        let mut session = ImportableSession {
            provider_scope: "fixture".into(),
            info: AgentSessionInfo {
                session_id: "abc".into(),
                cwd: None,
                title: None,
                updated_at: Some("2026-12-01T10:00:00Z".into()),
            },
            imported: false,
        };
        assert_eq!(session_detail(&session), "Updated 2026-12-01");
        session.info.updated_at = None;
        session.imported = true;
        assert_eq!(session_detail(&session), "abc \u{b7} already imported");
    }
}
