//! Settings → Providers for one project: which agents start turns there.

use super::*;

impl SettingsView {
    /// The agents of the picked project, each with its own switch.
    pub(super) fn project_agents_section(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(project) = self.scoped().cloned() else {
            return div().into_any_element();
        };
        let off = self.engine.providers_off(&project).unwrap_or_default();
        let on = self.engine.project_agents_on(&project);
        // One switch for a provider, whatever accounts it has.
        let mut providers: Vec<(String, String, bool)> = Vec::new();
        for agent in &self.agents {
            match providers.iter_mut().find(|(id, ..)| *id == agent.provider) {
                Some((.., enabled)) => *enabled |= agent.enabled,
                None => {
                    let name = (agent.label.split_once(" ("))
                        .map_or(agent.label.as_str(), |(name, _)| name);
                    providers.push((agent.provider.clone(), name.to_owned(), agent.enabled));
                }
            }
        }
        let rows = providers
            .into_iter()
            .map(|(provider, name, enabled)| {
                let refused = !self.engine.policy_allows_provider(&provider);
                let runs =
                    !refused && !off.contains(&provider) && (enabled || on.contains(&provider));
                let managed = self.engine.managed_policy().filter(|_| refused);
                let note: SharedString = match (runs, enabled) {
                    (false, _) if off.contains(&provider) => "Off for this project.",
                    (false, _) => "Off for all projects.",
                    (true, false) => "On for this project only.",
                    (true, true) => "Same as for all projects.",
                }
                .into();
                let note = managed.map_or(note, |policy| {
                    format!("Managed by {}.", policy.organization()).into()
                });
                let project = project.clone();
                let switch = Switch::new(SharedString::from(format!("project-agent-{provider}")))
                    .accessibility_label(format!("Use {name} in this project"))
                    .checked(runs)
                    .disabled(refused)
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        let saved = this.engine.set_project_agent(&project, &provider, *on);
                        this.notice = saved.err().map(|error| error.to_string().into());
                        cx.emit(SettingsEvent::ProvidersChanged);
                        cx.notify();
                    }));
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(name))
                            .child(div().text_xs().text_color(look.muted).child(note)),
                    )
                    .child(switch)
                    .into_any_element()
            })
            .collect();
        let body =
            v_flex()
                .gap_2()
                .child(card(look, rows))
                .child(
                    div().px_4().text_xs().text_color(look.muted).child(
                        "A running turn finishes. No new turn starts on an agent that is off.",
                    ),
                )
                .into_any_element();
        section_with_action(look, "Agents in this project", None, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, size, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn an_agent_is_switched_for_the_picked_project_alone(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&data.path().join("data")).unwrap();
        let [a, b] = ["a", "b"].map(|name| {
            let dir = data.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            engine.add_project(&dir).unwrap().id
        });
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(size(px(1200.), px(900.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.refresh_agents();
                view.select_tab(SettingsTab::Providers, window, cx);
                view.set_scope(Some(a.clone()), window, cx);
            });
            window.render_frame(app);
            window.click("project-agent-perihelion-demo", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(engine.providers_off(&a).unwrap(), ["perihelion-demo"]);
        assert!(engine.providers_off(&b).unwrap().is_empty());
    }
}
