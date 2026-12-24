//! The composer's one picker: who answers, on which model, how hard it thinks
//! and what it may do without asking.

use super::*;
use tempa_engine::AgentChoice;

/// The rail's entry for starred models of every agent.
const FAVORITES: &str = "favorites";
/// Rows and columns share one height, so no pick resizes the popup.
const PICKER_H: f32 = 346.;
/// At most this many rows; a longer list needs the search anyway.
///
/// shortcut: the list is not virtualised, do that when agents offer thousands.
const MAX_ROWS: usize = 300;

struct ModelRow {
    agent: usize,
    id: String,
    label: String,
    favorite: bool,
}

/// Whether an option tunes how long the model thinks, which every agent names
/// differently. That one leads the options column.
fn is_effort(spec: &OptionSpec) -> bool {
    let id = spec.id.to_lowercase();
    ["effort", "reason", "think", "thought", "variant"]
        .iter()
        .any(|word| id.contains(word))
}

fn capitalized(label: &str) -> String {
    let mut chars = label.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

impl OptionSpec {
    /// The label of the value in use.
    pub(super) fn current_label(&self) -> String {
        let label = self
            .values
            .iter()
            .find(|(value, _)| *value == self.current)
            .map_or(self.current.as_str(), |(_, label)| label);
        capitalized(label)
    }
}

impl Workspace {
    /// The agents a chat can pick, as indexes into `agents`.
    fn pickable_agents(&self) -> Vec<usize> {
        (0..self.agents.len())
            .filter(|&ix| {
                self.composer_scopes
                    .contains(&self.agents[ix].provider_scope())
            })
            .collect()
    }

    /// The agent the composer sends to, unless its account is disconnected.
    pub(super) fn picked_agent(&self) -> Option<&AgentChoice> {
        self.agents
            .get(self.agent_ix)
            .filter(|_| self.blocked_named_scope.is_none())
    }

    fn agent_models(&self, agent: usize) -> Vec<ModelRow> {
        let Some(choice) = self.agents.get(agent) else {
            return Vec::new();
        };
        let models = if agent == self.agent_ix {
            self.model_choices()
        } else {
            let mut models = self.project_models(choice);
            for preset in &choice.models {
                if !models.iter().any(|(id, _)| *id == preset.id) {
                    models.push((preset.id.clone(), preset.label.clone()));
                }
            }
            models
        };
        arrange_models(models, &self.settings.favorite_models, &choice.provider)
            .into_iter()
            .map(|(id, label, favorite)| ModelRow {
                agent,
                id,
                label,
                favorite,
            })
            .collect()
    }

    /// The models on show: every agent's while searching, else the rail's pick.
    fn model_rows(&self) -> Vec<ModelRow> {
        let agents = self.pickable_agents();
        let all = || agents.iter().flat_map(|&ix| self.agent_models(ix));
        if !self.model_query.is_empty() {
            return all()
                .filter(|row| {
                    let agent = &self.agents[row.agent].label;
                    matches_search(&self.model_query, &[&row.label, &row.id, agent])
                })
                .take(MAX_ROWS)
                .collect();
        }
        match self.model_rail.as_deref() {
            Some(FAVORITES) => all().filter(|row| row.favorite).collect(),
            Some(scope) => agents
                .iter()
                .find(|&&ix| self.agents[ix].provider_scope() == scope)
                .map(|&ix| self.agent_models(ix))
                .unwrap_or_default(),
            None => self.agent_models(self.agent_ix),
        }
    }

    /// Shows the models behind a rail entry. An agent whose models nobody
    /// asked for yet becomes the pick, which starts that question.
    fn show_rail(&mut self, scope: &str, cx: &mut Context<Self>) {
        self.model_rail = Some(scope.to_owned());
        let agent = self.agents.iter().position(|agent| {
            agent.provider_scope() == scope && composer_pick_allowed(&self.engine, agent)
        });
        if let Some(agent) = agent
            && self.agent_models(agent).is_empty()
        {
            self.select_agent(agent, cx);
            self.remember_pick();
        }
        cx.notify();
    }

    fn pick_model(&mut self, scope: &str, model: String, cx: &mut Context<Self>) {
        let current = self
            .picked_agent()
            .is_some_and(|agent| agent.provider_scope() == scope);
        if !current {
            // The popup can outlive a settings refresh; never resolve an old
            // row to a different account after a reorder or removal.
            let agent = self.agents.iter().position(|agent| {
                agent.provider_scope() == scope && composer_pick_allowed(&self.engine, agent)
            });
            let Some(agent) = agent else {
                self.composer_scopes.remove(scope);
                cx.notify();
                return;
            };
            self.select_agent(agent, cx);
        }
        self.select_model(model, cx);
        self.remember_pick();
    }

    /// The composer's `Opus 5.5 Medium` button and the popup it opens.
    pub(super) fn model_picker(&self, disabled: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut agents = self.pickable_agents();
        let blocked = self.blocked_named_scope.is_some();
        if agents.is_empty() {
            return Button::new("connect-provider")
                .small()
                .outline()
                .label(if blocked {
                    "Reconnect provider"
                } else {
                    "Connect provider"
                })
                .tooltip("Open Settings → Providers")
                .on_click(cx.listener(|this, _, window, cx| this.open_provider_setup(window, cx)))
                .into_any_element();
        }
        let muted = cx.theme().muted_foreground;
        let agent = self.picked_agent();
        // A chat keeps its agent on the rail while that agent is unavailable.
        if agent.is_some() && !agents.contains(&self.agent_ix) {
            agents.insert(0, self.agent_ix);
        }
        let active = self.active_model().unwrap_or_default();
        let model = self
            .model_choices()
            .into_iter()
            .find(|(id, _)| *id == active)
            .map(|(_, label)| label)
            .unwrap_or_else(|| model_label(&active));
        let model = match agent {
            None if blocked => "Account disconnected".to_owned(),
            None => "Choose a model".to_owned(),
            Some(agent) if model.is_empty() => agent.label.clone(),
            Some(_) => model,
        };
        let options = agent.map(|_| self.option_specs()).unwrap_or_default();
        let effort = options
            .iter()
            .find(|spec| is_effort(spec))
            .map(OptionSpec::current_label);
        let name = [
            agent.map(|agent| agent.label.clone()),
            Some(model.clone()),
            effort.clone(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
        let frame = self.motion.model_picker.current_frame();
        Popover::new("model-picker")
            // Grows upward from the button, so filtering never moves it.
            .anchor(gpui_kit::Anchor::BottomRight)
            .open(self.model_menu_open && !disabled)
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                this.model_menu_open = *open;
                this.model_rail = None;
                if !open {
                    this.model_search
                        .update(cx, |state, cx| state.set_value("", window, cx));
                }
                cx.notify();
            }))
            .track_focus(&self.model_search.focus_handle(cx))
            .trigger(
                Button::new("model-picker-button")
                    .custom(timeline::quiet(cx))
                    .small()
                    .h(px(28.))
                    .px_2()
                    .min_w_0()
                    .accessibility_label(format!("Choose model: {name}"))
                    .disabled(disabled)
                    .tooltip(name)
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_1p5()
                            .font_medium()
                            .children(
                                agent.map(|agent| {
                                    identity::provider_mark(&agent.provider, 16., muted)
                                }),
                            )
                            .child(
                                div()
                                    .max_w(px(224.))
                                    .min_w_0()
                                    .truncate()
                                    .text_color(cx.theme().foreground.opacity(0.8))
                                    .child(model),
                            )
                            .children(
                                effort.map(|effort| div().max_w(px(96.)).truncate().child(effort)),
                            ),
                    ),
            )
            .appearance(false)
            .child(
                v_flex()
                    .id("model-picker-surface")
                    .test_support()
                    .relative()
                    .opacity(frame.opacity())
                    .popover_style(cx)
                    .rounded(cx.theme().radius_lg)
                    .overflow_hidden()
                    .w(px(552.))
                    .child(
                        h_flex()
                            .items_stretch()
                            .h(px(PICKER_H))
                            .child(self.render_agent_rail(&agents, cx))
                            .child(self.render_model_list(&active, cx))
                            .child(self.render_options_column(options, cx)),
                    )
                    .child(self.render_permissions(cx))
                    .child(frame.capture()),
            )
            .into_any_element()
    }

    /// The agents down the popup's left edge; one click shows its models.
    fn render_agent_rail(&self, agents: &[usize], cx: &mut Context<Self>) -> AnyElement {
        let shown = match &self.model_rail {
            Some(scope) => Some(scope.clone()),
            None => self.picked_agent().map(AgentChoice::provider_scope),
        };
        let ink = cx.theme().foreground;
        let rail_button = |scope: String, label: String, cx: &mut Context<Self>| {
            let selected = self.model_query.is_empty() && shown.as_ref() == Some(&scope);
            Button::new(SharedString::from(format!("model-rail-{scope}")))
                .ghost()
                .size(px(36.))
                .selected(selected)
                .toggled(selected)
                .accessibility_label(label.clone())
                .tooltip(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_rail(&scope, cx);
                    this.model_search.update(cx, |state, cx| {
                        state.set_value("", window, cx);
                        state.focus(window, cx);
                    });
                }))
        };
        v_flex()
            .id("agent-picker")
            .w(px(44.))
            .flex_none()
            .p_1()
            .gap_1()
            .overflow_y_scroll()
            .child(
                rail_button(FAVORITES.into(), "Favorites".into(), cx)
                    .child(Icon::new(IconName::Star).size(px(20.))),
            )
            .child(div().h(px(1.)).flex_none().bg(cx.theme().border))
            .children(agents.iter().map(|&ix| {
                let agent = &self.agents[ix];
                rail_button(agent.provider_scope(), agent.label.clone(), cx)
                    .child(identity::provider_mark(&agent.provider, 20., ink))
            }))
            .into_any_element()
    }

    fn render_model_list(&self, active: &str, cx: &mut Context<Self>) -> AnyElement {
        let accent = cx.theme().accent;
        let muted = cx.theme().muted_foreground;
        let rows: Vec<AnyElement> =
            self.model_rows()
                .into_iter()
                .map(|row| {
                    let agent = &self.agents[row.agent];
                    let current = row.agent == self.agent_ix && self.blocked_named_scope.is_none();
                    let checked = current && row.id == active;
                    let scope = agent.provider_scope();
                    let group = SharedString::from(if current {
                        format!("model-choice-{}", row.id)
                    } else {
                        format!("model-choice-{scope}-{}", row.id)
                    });
                    let key = favorite_key(&agent.provider, &row.id);
                    let star_label = if row.favorite {
                        "Remove from favorites"
                    } else {
                        "Add to favorites"
                    };
                    let star = Button::new(SharedString::from(format!("star-{scope}-{}", row.id)))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Star)
                        .accessibility_label(star_label)
                        .tooltip(star_label)
                        .map(|star| {
                            if row.favorite {
                                star.text_color(theme::palette(cx).warning)
                            } else {
                                star.text_color(muted)
                            }
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_favorite_model(&key, cx);
                        }));
                    let mark = identity::provider_mark(&agent.provider, 16., muted);
                    let model = row.id;
                    Row::new(h_flex(), group.clone(), accent.opacity(0.), accent)
                        .group(group.clone())
                        .w_full()
                        .h(px(32.))
                        .flex_none()
                        .gap_2()
                        .pl_2()
                        .pr_1()
                        .rounded(cx.theme().radius)
                        .text_sm()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.pick_model(&scope, model.clone(), cx)
                        }))
                        .child(mark)
                        .child(div().min_w_0().truncate().child(row.label))
                        .when(checked, |row| {
                            row.child(Icon::new(IconName::Check).size(px(14.)).flex_none())
                        })
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex_none()
                                .when(!row.favorite, |star| {
                                    star.opacity(0.).group_hover(group, |star| star.opacity(1.))
                                })
                                .child(star),
                        )
                        .into_any_element()
                })
                .collect();
        let empty = rows.is_empty().then(|| {
            div().px_2().py_1p5().text_sm().text_color(muted).child(
                if !self.model_query.is_empty() {
                    "No models match"
                } else if self.model_rail.as_deref() == Some(FAVORITES) {
                    "Star a model to keep it here"
                } else {
                    "Models show once this agent has started"
                },
            )
        });
        v_flex()
            .flex_1()
            .min_w_0()
            .border_l_1()
            .border_color(cx.theme().border.opacity(0.7))
            .bg(cx.theme().muted.opacity(0.4))
            .child(
                div().px_3().pt_2p5().child(
                    div()
                        .h(px(33.))
                        .border_b_1()
                        .border_color(cx.theme().border.opacity(0.7))
                        .child(
                            Input::new(&self.model_search)
                                .appearance(false)
                                .small()
                                .prefix(Icon::new(IconName::Search).small().text_color(muted)),
                        ),
                ),
            )
            .child(
                v_flex()
                    .id("model-choices")
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .py_2()
                    .overflow_y_scroll()
                    .children(rows)
                    .children(empty),
            )
            .into_any_element()
    }

    /// Effort levels first, then whatever else the agent lets you tune.
    fn render_options_column(
        &self,
        mut options: Vec<OptionSpec>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let accent = cx.theme().accent;
        let muted = cx.theme().muted_foreground;
        // Keeps the agent's own order otherwise.
        options.sort_by_key(|spec| !is_effort(spec));
        let heading = |label: SharedString| {
            div()
                .flex_none()
                .text_sm()
                .text_color(muted)
                .truncate()
                .child(label)
        };
        let first = options
            .first()
            .map_or("Effort".into(), |spec| SharedString::from(&spec.label));
        let none = options.is_empty();
        let sections = options.into_iter().enumerate().map(|(nth, spec)| {
            let OptionSpec {
                id,
                label,
                current,
                values,
            } = spec;
            v_flex()
                .id(SharedString::from(format!("option-{id}")))
                .w_full()
                .gap_0p5()
                .when(nth > 0, |section| {
                    section
                        .mt_1()
                        .pt_1()
                        .border_t_1()
                        .border_color(cx.theme().border.opacity(0.7))
                        .child(heading(label.into()).px_2().py_1())
                })
                .children(values.into_iter().map(|(value, label)| {
                    let checked = value == current;
                    let row = SharedString::from(format!("option-{id}-{value}"));
                    let id = id.clone();
                    Row::new(h_flex(), row, accent.opacity(0.), accent)
                        .w_full()
                        .h(px(32.))
                        .flex_none()
                        .gap_2()
                        .px_2()
                        .rounded(cx.theme().radius)
                        .text_sm()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_option(id.clone(), value.clone(), cx)
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(capitalized(&label)),
                        )
                        .when(checked, |row| {
                            row.child(Icon::new(IconName::Check).size(px(14.)).flex_none())
                        })
                }))
        });
        v_flex()
            .w(px(192.))
            .flex_none()
            .border_l_1()
            .border_color(cx.theme().border.opacity(0.7))
            .bg(cx.theme().muted.opacity(0.4))
            .child(
                div().px_3().pt_2p5().child(
                    h_flex()
                        .h(px(33.))
                        .pb_1p5()
                        .border_b_1()
                        .border_color(cx.theme().border.opacity(0.7))
                        .child(heading(first)),
                ),
            )
            .child(
                v_flex()
                    .id("model-options")
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .py_2()
                    .overflow_y_scroll()
                    .when(none, |column| {
                        column.child(heading("No effort levels".into()).px_2().py_1p5())
                    })
                    .children(sections),
            )
            .into_any_element()
    }

    /// What the agent may do without asking, along the popup's bottom edge.
    fn render_permissions(&self, cx: &mut Context<Self>) -> AnyElement {
        let input = cx.theme().input;
        h_flex()
            .id("runtime-mode")
            .w_full()
            .px_3()
            .py_2()
            .gap_3()
            .border_t_1()
            .border_color(cx.theme().border.opacity(0.7))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .child(format!("Permissions: {}", self.runtime_mode.label())),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.runtime_mode.description()),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .p_0p5()
                    .rounded(px(10.))
                    .bg(input.opacity(0.4))
                    .children(RuntimeMode::ALL.iter().map(|&mode| {
                        let checked = mode == self.runtime_mode;
                        Button::new(SharedString::from(format!("runtime-mode-{}", mode.id())))
                            .custom(timeline::quiet(cx))
                            .small()
                            .w(px(36.))
                            .icon(permission_icon(mode))
                            .toggled(checked)
                            .when(checked, |button| {
                                button
                                    .bg(input.opacity(0.72))
                                    .text_color(cx.theme().foreground)
                            })
                            .accessibility_label(mode.label())
                            .tooltip(format!("{}: {}", mode.label(), mode.description()))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.set_runtime_mode(mode, cx)),
                            )
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_options_are_told_from_the_rest_and_read_well() {
        let spec = |id: &str| OptionSpec {
            id: id.into(),
            label: id.into(),
            current: "high".into(),
            values: vec![("low".into(), "low".into()), ("high".into(), "high".into())],
        };
        for id in ["reasoning_effort", "thinking", "thought_level", "variant"] {
            assert!(is_effort(&spec(id)), "{id}");
        }
        assert!(!is_effort(&spec("agent")));
        assert_eq!(spec("effort").current_label(), "High");
        assert_eq!(capitalized(""), "");
    }
}
