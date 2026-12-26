//! Settings → Tools for one project: the MCP servers and skills its chats
//! get, and a server of its own.

use super::*;
use crate::workspace::project_overrides::SKILLS_NOTE;

impl SettingsView {
    /// The servers of the picked project, then the skills.
    pub(super) fn project_tools_section(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(project) = self.scoped().cloned() else {
            return div().into_any_element();
        };
        let own = self.engine.project_defaults(&project).unwrap_or_default();
        let servers = self.engine.mcp_project_servers(&project);
        let rows: Vec<AnyElement> = servers
            .iter()
            .map(|server| {
                let here = server.project.is_some();
                let (name, base) = (server.name.clone(), server.enabled);
                let on = own.mcp_enabled.get(&name).copied().unwrap_or(base);
                let sign_in = here.then(|| self.render_mcp_sign_in_row(server, look, cx));
                let id = server.id.clone();
                let remove = here.then(|| {
                    Button::new(SharedString::from(format!("project-mcp-rm-{id}")))
                        .accessibility_label(format!("Remove {name}"))
                        .ghost()
                        .small()
                        .icon(IconName::Trash)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            match this.engine.remove_mcp_server(&id) {
                                Ok(saved) => this.adopt_saved(
                                    |s| s.mcp_servers.clone_from(&saved.mcp_servers),
                                    cx,
                                ),
                                Err(error) => this.notice = Some(error.to_string().into()),
                            }
                            cx.notify();
                        }))
                });
                let project = project.clone();
                let switch = Switch::new(SharedString::from(format!("project-mcp-{name}")))
                    .accessibility_label(format!("Use {name} in this project"))
                    .checked(on)
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        let (name, on) = (name.clone(), *on);
                        this.edit_project(&project, cx, |own| {
                            own.mcp_enabled.remove(&name);
                            if on != base {
                                own.mcp_enabled.insert(name, on);
                            }
                        });
                    }));
                let from = if here {
                    "Only in this project"
                } else {
                    "From all projects"
                };
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_3()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(server.name.clone()))
                            .child(div().text_xs().text_color(look.muted).child(from))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(look.mono.clone())
                                    .text_color(look.muted)
                                    .truncate()
                                    .child(mcp::summary(server)),
                            )
                            .children(sign_in.flatten()),
                    )
                    .child(switch)
                    .children(remove)
                    .into_any_element()
            })
            .collect();
        let toggle = Button::new("toggle-add-mcp")
            .ghost()
            .small()
            .icon(if self.show_add_mcp {
                IconName::Close
            } else {
                IconName::Plus
            })
            .label(if self.show_add_mcp {
                "Cancel"
            } else {
                "Add server"
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.show_add_mcp = !this.show_add_mcp;
                if !this.show_add_mcp {
                    this.reset_mcp_form(window, cx);
                }
                cx.notify();
            }))
            .into_any_element();
        let list = if rows.is_empty() {
            card(
                look,
                vec![
                    div()
                        .p_4()
                        .text_xs()
                        .text_color(look.muted)
                        .child("No MCP servers yet. Add a server for this project's chats.")
                        .into_any_element(),
                ],
            )
        } else {
            card(look, rows)
        };
        let body = v_flex()
            .gap_2()
            .child(list)
            .when(self.show_add_mcp, |col| {
                col.child(self.render_mcp_form(look, cx))
            })
            .children(self.project_skills(look, &project, &own, cx))
            .into_any_element();
        section_with_action(look, Group::Mcp.title(), Some(toggle), body)
    }

    fn project_skills(
        &self,
        look: &Look,
        project: &ProjectId,
        own: &perihelion_engine::ProjectDefaults,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.mcp.skills.is_empty() {
            return None;
        }
        let fixed = self.locked_by(&["disabled_skills"]);
        let rows = (self.mcp.skills.iter())
            .map(|name| {
                let off = self.settings.disabled_skills.contains(name);
                let on = !own.disabled_skills.get(name).copied().unwrap_or(off);
                let (skill, project) = (name.clone(), project.clone());
                let switch = Switch::new(SharedString::from(format!("project-skill-{name}")))
                    .accessibility_label(format!("Give agents the skill {name}"))
                    .checked(on)
                    .disabled(fixed.is_some())
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        let (skill, on) = (skill.clone(), *on);
                        this.edit_project(&project, cx, |own| {
                            own.disabled_skills.remove(&skill);
                            if on == off {
                                own.disabled_skills.insert(skill, !on);
                            }
                        });
                    }));
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .child(div().flex_1().min_w_0().text_sm().child(name.clone()))
                    .child(managed_note(fixed.clone(), switch))
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .gap_2()
                .child(div().text_sm().child("Skills"))
                .child(div().text_xs().text_color(look.muted).child(SKILLS_NOTE))
                .child(card(look, rows))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, size, test::TestWindowExt as _};
    use perihelion_engine::McpServerConfig;

    #[gpui_kit::test]
    fn a_project_adds_and_switches_servers_for_itself_alone(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&data.path().join("data")).unwrap();
        let [a, b] = ["a", "b"].map(|name| {
            let dir = data.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            engine.add_project(&dir).unwrap().id
        });
        engine
            .save_mcp_server(McpServerConfig {
                name: "shared".into(),
                command: "shared-mcp".into(),
                enabled: true,
                ..McpServerConfig::default()
            })
            .unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(size(px(1200.), px(1600.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::Tools, window, cx);
                view.set_scope(Some(a.clone()), window, cx);
            });
            window.render_frame(app);
            window.click("project-mcp-shared", app);
            view.update(app, |view, cx| {
                let own = McpServerConfig {
                    name: "tracker".into(),
                    command: "tracker-mcp".into(),
                    ..McpServerConfig::default()
                };
                view.fill_mcp_form(&own, window, cx);
                view.add_mcp_server(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let on = |project| -> Vec<String> {
            (engine.mcp_servers_of(project).into_iter())
                .filter(|server| server.enabled)
                .map(|server| server.name)
                .collect()
        };
        assert_eq!(on(&a), ["tracker"]);
        assert_eq!(on(&b), ["shared"]);
    }
}
