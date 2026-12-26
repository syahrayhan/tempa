//! The composer's one picker: who answers, on which model, how hard it thinks
//! and what it may do without asking.

use super::*;
use crate::workspace::multi_model::ModelPick;
use gpui_kit::ClickEvent;
use perihelion_engine::AgentChoice;

/// The rail's entry for starred models of every agent.
const FAVORITES: &str = "favorites";
/// Rows and columns share one height, so no pick resizes the popup.
const PICKER_H: f32 = 346.;
/// At most this many rows; a longer list needs the search anyway.
///
/// shortcut: the list is not virtualised, do that when agents offer thousands.
const MAX_ROWS: usize = 300;

pub(in crate::workspace) struct ModelRow {
    pub(in crate::workspace) agent: usize,
    pub(in crate::workspace) id: String,
    pub(in crate::workspace) label: String,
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

/// One pick in the popup: a button that looks like a line of a list.
fn choice(id: SharedString, label: &str, checked: bool, busy: bool, cx: &App) -> Button {
    let (accent, ink) = (cx.theme().accent, cx.theme().foreground);
    Button::new(id)
        .custom(
            timeline::quiet(cx)
                .hover(accent)
                .active(accent)
                .foreground(ink)
                .hover_foreground(ink),
        )
        .w_full()
        .h(px(32.))
        .flex_none()
        .px_2()
        .justify_start()
        .rounded(cx.theme().radius)
        .text_sm()
        .toggled(checked)
        .disabled(busy)
        .accessibility_label(label.to_owned())
}

fn checkmark() -> Icon {
    Icon::new(IconName::Check).size(px(14.)).flex_none()
}

impl Workspace {
    /// The agents a chat can pick, as indexes into `agents`. A chat keeps its
    /// own agent while that one is unavailable.
    pub(in crate::workspace) fn pickable_agents(&self) -> Vec<usize> {
        let kept = self.picked_agent().map(|_| self.agent_ix);
        (0..self.agents.len())
            .filter(|&ix| !self.off_here(&self.agents[ix]))
            .filter(|&ix| Some(ix) == kept || self.is_usable(ix))
            .collect()
    }

    fn is_usable(&self, agent: usize) -> bool {
        self.composer_scopes
            .contains(&self.agents[agent].provider_scope())
    }

    /// Whether any agent can take a message; without one the picker offers to
    /// connect one instead.
    pub(super) fn has_usable_agent(&self) -> bool {
        (0..self.agents.len()).any(|ix| self.is_usable(ix))
    }

    /// Opens the picker with every agent's kept model list at hand.
    pub(in crate::workspace) fn open_model_menu(&mut self, cx: &mut Context<Self>) {
        for ix in self.pickable_agents() {
            self.load_kept_models(ix);
        }
        self.model_menu_open = true;
        cx.notify();
    }

    pub(in crate::workspace) fn toggle_model_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model_menu_open {
            self.close_model_menu(window, cx);
        } else {
            self.open_model_menu_from_key(window, cx);
        }
    }

    /// The picker with the focus in its search box, where its own keys work.
    pub(in crate::workspace) fn open_model_menu_from_key(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel == Panel::Chat && self.open.is_some() && self.has_usable_agent() {
            self.uncover_chat(window, cx);
            self.close_composer_menus(window, cx);
            self.open_model_menu(cx);
            self.model_search
                .update(cx, |state, cx| state.focus(window, cx));
        }
    }

    fn close_model_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model_menu_open = false;
        self.model_rail = None;
        self.model_search
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.composer
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Shows the models of the rail's next or previous entry, wrapping around.
    pub(in crate::workspace) fn step_model_rail(&mut self, forward: bool, cx: &mut Context<Self>) {
        let mut entries = vec![FAVORITES.to_owned()];
        entries.extend(
            self.pickable_agents()
                .into_iter()
                .map(|ix| self.agents[ix].provider_scope()),
        );
        let shown = self
            .model_rail
            .clone()
            .or_else(|| self.picked_agent().map(AgentChoice::provider_scope));
        let at = entries
            .iter()
            .position(|entry| Some(entry) == shown.as_ref());
        let step = if forward { 1 } else { entries.len() - 1 };
        let next = at.map_or(0, |at| (at + step) % entries.len());
        self.show_rail(&entries[next], cx);
    }

    /// Picks the `ix`th model on show, as its number key says, and closes.
    pub(in crate::workspace) fn jump_to_model(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.model_menu_open || self.preparing_open() || self.turn_running() {
            return;
        }
        if let Some(row) = self.model_rows().into_iter().nth(ix) {
            let scope = self.agents[row.agent].provider_scope();
            self.pick_model(&scope, row.id, cx);
            self.close_model_menu(window, cx);
        }
    }

    /// One effort level up or down, stopping at either end.
    pub(in crate::workspace) fn step_effort(&mut self, up: bool, cx: &mut Context<Self>) {
        if self.picked_agent().is_none() || self.preparing_open() || self.turn_running() {
            return;
        }
        let Some(spec) = self.option_specs().into_iter().find(is_effort) else {
            return;
        };
        let at = spec
            .values
            .iter()
            .position(|(value, _)| *value == spec.current);
        let next = match at {
            Some(at) if up => (at + 1).min(spec.values.len().saturating_sub(1)),
            Some(at) => at.saturating_sub(1),
            None => 0,
        };
        if at != Some(next)
            && let Some((value, label)) = spec.values.get(next).cloned()
        {
            self.notice = Some(format!("{}: {}", spec.label, capitalized(&label)).into());
            self.select_option(spec.id, value, cx);
            cx.notify();
        }
    }

    /// The agent the composer sends to, unless its account is disconnected.
    pub(in crate::workspace) fn picked_agent(&self) -> Option<&AgentChoice> {
        self.agents
            .get(self.agent_ix)
            .filter(|_| self.blocked_named_scope.is_none())
    }

    pub(in crate::workspace) fn agent_models(&self, agent: usize) -> Vec<ModelRow> {
        let Some(choice) = self.agents.get(agent) else {
            return Vec::new();
        };
        let models = if agent == self.agent_ix {
            self.model_choices()
        } else {
            let mut models = self.known_models(choice);
            for preset in &choice.models {
                if !models.iter().any(|(id, _)| *id == preset.id) {
                    models.push((preset.id.clone(), preset.label.clone()));
                }
            }
            models
        };
        let own = self.settings.instances.get(&choice.provider_scope());
        // A hidden model that the composer or the default holds stays.
        let models = picker_models(models, own, |id| {
            self.settings.default_model_id.as_deref() == Some(id)
                || agent == self.agent_ix
                    && self.selected_model.as_deref().unwrap_or(&choice.model) == id
        });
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

    /// Whether the agent on show is still being asked for its models.
    fn models_loading(&self) -> bool {
        let agent = match self.model_rail.as_deref() {
            Some(scope) => self
                .agents
                .iter()
                .find(|agent| agent.provider_scope() == scope),
            None => self.picked_agent(),
        };
        agent.is_some_and(|agent| self.probing_models.contains(&catalog_scope(agent)))
    }

    /// Enter in the search box takes the first match; with Shift it adds it.
    pub(in crate::workspace) fn pick_first_match(&mut self, add: bool, cx: &mut Context<Self>) {
        if self.model_query.is_empty() || self.preparing_open() || self.turn_running() {
            return;
        }
        if let Some(row) = self.model_rows().into_iter().next() {
            let scope = self.agents[row.agent].provider_scope();
            if add && self.offers_several_models() {
                let (model, label) = (row.id, row.label);
                self.toggle_model_pick(
                    ModelPick {
                        scope,
                        model,
                        label,
                    },
                    cx,
                );
            } else {
                self.clear_model_picks();
                self.pick_model(&scope, row.id, cx);
            }
        }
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
            None => agents
                .iter()
                .find(|&&ix| ix == self.agent_ix)
                .or_else(|| agents.first())
                .map(|&ix| self.agent_models(ix))
                .unwrap_or_default(),
        }
    }

    /// Shows the models behind a rail entry, asking an agent for them when
    /// nobody did yet. Only a model picks the agent.
    fn show_rail(&mut self, scope: &str, cx: &mut Context<Self>) {
        self.model_rail = Some(scope.to_owned());
        let agent = self
            .pickable_agents()
            .into_iter()
            .find(|&ix| self.agents[ix].provider_scope() == scope);
        if let Some(agent) = agent {
            self.load_models(agent, cx);
        }
        cx.notify();
    }

    pub(in crate::workspace) fn pick_model(
        &mut self,
        scope: &str,
        model: String,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .picked_agent()
            .is_some_and(|agent| agent.provider_scope() == scope);
        if !current {
            // The popup can outlive a settings refresh; never resolve an old
            // row to a different account after a reorder or removal.
            let agent = self.agents.iter().position(|agent| {
                agent.provider_scope() == scope
                    && composer_pick_allowed(&self.engine, agent)
                    && !self.off_here(agent)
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
    /// While the agent works only the permissions in it can change: they
    /// count from the next request on.
    pub(super) fn model_picker(&self, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let agents = self.pickable_agents();
        let blocked = self.blocked_named_scope.is_some();
        if !self.has_usable_agent() {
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
        let several = self.several_models();
        let model = several.map_or(model, |picks| match picks {
            [only] => only.label.clone(),
            _ => format!("{} models", picks.len()),
        });
        let options = agent.map(|_| self.option_specs()).unwrap_or_default();
        let effort_spec = options
            .iter()
            .find(|spec| is_effort(spec) && several.is_none());
        let effort = effort_spec.map(OptionSpec::current_label);
        let bars = effort_spec
            .filter(|_| self.settings.effort_bars)
            .and_then(|spec| effort_bars::levels(&spec.values, &spec.current));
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
            .open(self.model_menu_open)
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                this.model_rail = None;
                if *open {
                    this.open_model_menu(cx);
                } else {
                    this.model_menu_open = false;
                    this.model_search
                        .update(cx, |state, cx| state.set_value("", window, cx));
                }
                cx.notify();
            }))
            .track_focus(&self.model_search.focus_handle(cx))
            .trigger_style(gpui_kit::StyleRefinement::default().min_w_0())
            .trigger(
                Button::new("model-picker-button")
                    .custom(timeline::quiet(cx))
                    .small()
                    .h(px(28.))
                    .px_2()
                    .min_w_0()
                    .flex_shrink(1.)
                    .accessibility_label(format!("Choose model: {name}"))
                    .tooltip(name)
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_1p5()
                            .font_medium()
                            .children(agent.map(|agent| {
                                let mark = identity::provider_mark(&agent.provider, 16., muted);
                                let accent = identity::account_accent(
                                    &self.settings,
                                    &agent.provider_scope(),
                                );
                                identity::with_accent(mark, accent, cx.theme().background)
                            }))
                            .child(
                                div()
                                    .max_w(px(224.))
                                    .min_w_0()
                                    .truncate()
                                    .text_color(cx.theme().foreground.opacity(0.8))
                                    .child(model),
                            )
                            .children(effort.filter(|_| bars.is_none()).map(|effort| {
                                div().max_w(px(96.)).min_w_0().truncate().child(effort)
                            }))
                            .children(bars.map(|bars| effort_bars::render(bars, cx))),
                    ),
            )
            .appearance(false)
            .child(
                v_flex()
                    .id("model-picker-surface")
                    .key_context("PerihelionModelPicker")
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
                            .child(self.render_model_list(&active, busy, cx))
                            .child(self.render_options_column(options, busy, cx)),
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
                let scope = agent.provider_scope();
                let accent = identity::account_accent(&self.settings, &scope);
                let mark = identity::provider_mark(&agent.provider, 20., ink);
                let mark = identity::with_accent(mark, accent, cx.theme().popover);
                rail_button(scope, agent.label.clone(), cx).child(mark)
            }))
            .into_any_element()
    }

    fn render_model_list(&self, active: &str, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let rows: Vec<AnyElement> = self
            .model_rows()
            .into_iter()
            .map(|row| {
                let agent = &self.agents[row.agent];
                let current = row.agent == self.agent_ix && self.blocked_named_scope.is_none();
                let scope = agent.provider_scope();
                let checked = match self.several_models() {
                    Some(picks) => picks.iter().any(|p| p.scope == scope && p.model == row.id),
                    None => current && row.id == active,
                };
                let id = SharedString::from(if current {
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
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.toggle_favorite_model(&key, cx)),
                    );
                let mark = identity::provider_mark(&agent.provider, 16., muted);
                let pick = ModelPick {
                    scope: scope.clone(),
                    model: row.id.clone(),
                    label: row.label.clone(),
                };
                let model = row.id;
                let group = SharedString::from(format!("{id}-row"));
                div()
                    .group(group.clone())
                    .relative()
                    .w_full()
                    .flex_none()
                    .child(
                        choice(id, &row.label, checked, busy, cx)
                            .pr(px(32.))
                            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                                if event.modifiers().shift && this.offers_several_models() {
                                    this.toggle_model_pick(pick.clone(), cx);
                                } else {
                                    this.clear_model_picks();
                                    this.pick_model(&scope, model.clone(), cx);
                                }
                            }))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .child(mark)
                                    .child(div().min_w_0().truncate().child(row.label.clone()))
                                    .children(checked.then(checkmark)),
                            ),
                    )
                    .child(
                        h_flex()
                            .absolute()
                            .right_1()
                            .top_0()
                            .h_full()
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
                } else if self.models_loading() {
                    "Asking the agent for its models…"
                } else {
                    "This agent didn't name its models"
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
        busy: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
                    let label = capitalized(&label);
                    choice(row, &label, checked, busy, cx)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_option(id.clone(), value.clone(), cx)
                        }))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                                .children(checked.then(checkmark)),
                        )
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

    #[gpui_kit::test]
    fn an_agent_turned_off_for_the_project_is_not_offered(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{base::Root, test::TestWindowExt as _};
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        engine
            .create_thread(&project.id, "Off", Isolation::ProjectRoot)
            .unwrap();
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let frame = cx.open_window(gpui_kit::size(px(1400.), px(780.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, w, app| {
            app.set_reduce_motion(true);
            let (off, on) = workspace.update(app, |ws, cx| {
                ws.agents.truncate(2);
                for (ix, agent) in ws.agents.iter_mut().enumerate() {
                    agent.available = true;
                    agent.models = vec![perihelion_acp::PresetModel {
                        id: format!("model-{ix}"),
                        label: format!("Model {ix}"),
                    }];
                }
                ws.agent_ix = 0;
                ws.blocked_named_scope = None;
                ws.composer_scopes = ws.agents.iter().map(AgentChoice::provider_scope).collect();
                let defaults = perihelion_engine::ProjectDefaults {
                    disabled_providers: vec![ws.agents[0].provider.clone()],
                    ..Default::default()
                };
                engine
                    .save_project_defaults(&project.id, &defaults)
                    .unwrap();
                ws.reload_off_providers();
                assert_eq!(
                    crate::workspace::default_agent_ix(&ws.settings, &ws.agents, &ws.off_providers),
                    1
                );
                cx.notify();
                (ws.agents[0].provider_scope(), ws.agents[1].provider_scope())
            });
            w.render_frame(app);
            w.click("model-picker-button", app);
            w.render_frame(app);
            let rail = |scope: &str| SharedString::from(format!("model-rail-{scope}"));
            assert!(w.try_find(rail(&off)).is_none(), "the off agent is offered");
            assert!(w.try_find(rail(&on)).is_some());
            assert!(w.try_find("model-choice-model-0").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn permissions_stay_open_to_change_while_the_agent_works(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{base::Root, test::TestWindowExt as _};
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        engine
            .create_thread(&project.id, "Busy", Isolation::ProjectRoot)
            .unwrap();
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let frame = cx.open_window(gpui_kit::size(px(1400.), px(780.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, w, app| {
            app.set_reduce_motion(true);
            let scope = workspace.update(app, |ws, cx| {
                // Whatever this machine has installed: one agent, out of reach,
                // that the chat is on, and one that is ready.
                ws.agents.truncate(2);
                for (ix, agent) in ws.agents.iter_mut().enumerate() {
                    agent.available = ix == 1;
                    agent.models = vec![perihelion_acp::PresetModel {
                        id: format!("model-{ix}"),
                        label: format!("Model {ix}"),
                    }];
                }
                ws.agent_ix = 0;
                ws.blocked_named_scope = None;
                ws.composer_scopes = HashSet::from([ws.agents[1].provider_scope()]);
                ws.runtime_mode = RuntimeMode::FullAccess;
                ws.open.as_mut().unwrap().running = Some("agent".into());
                cx.notify();
                ws.agents[0].provider_scope()
            });
            w.render_frame(app);
            w.click("model-picker-button", app);
            w.render_frame(app);
            // The chat's own agent is there although it can't start now.
            assert!(
                w.try_find(SharedString::from(format!("model-rail-{scope}")))
                    .is_some()
            );
            assert!(w.try_find("model-choice-model-0").is_some());
            w.click("model-choice-model-0", app);
            assert_eq!(
                workspace.read(app).selected_model,
                None,
                "models wait for the turn"
            );
            let approval = RuntimeMode::ALL[0];
            w.click(
                SharedString::from(format!("runtime-mode-{}", approval.id())),
                app,
            );
            assert_eq!(workspace.read(app).runtime_mode, approval);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn each_chat_keeps_its_mode_and_a_shortcut_opens_the_menu(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{base::Root, test::TestWindowExt as _};
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let [first, second] = ["First", "Second"].map(|title| {
            engine
                .create_thread(&project.id, title, Isolation::ProjectRoot)
                .unwrap()
                .id
        });
        cx.update(|app| {
            gpui_kit::init(app);
            crate::workspace::init(app);
        });
        let mut workspace = None;
        let frame = cx.open_window(gpui_kit::size(px(1400.), px(780.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, w, app| {
            workspace.update(app, |ws, cx| {
                ws.open_thread(&first, w, cx);
                ws.set_runtime_mode(RuntimeMode::FullAccess, cx);
                ws.open_thread(&second, w, cx);
                assert_eq!(ws.runtime_mode, RuntimeMode::ApprovalRequired);
                ws.open_thread(&first, w, cx);
                assert_eq!(ws.runtime_mode, RuntimeMode::FullAccess);
                assert_eq!(ws.settings.runtime_mode, RuntimeMode::ApprovalRequired);
                assert!(!ws.model_menu_open);
            });
            w.render_frame(app);
            let main = if cfg!(target_os = "macos") {
                "cmd"
            } else {
                "ctrl"
            };
            w.press(&format!("{main}-shift-a"), app);
            assert!(workspace.read(app).composer_menu_open(w));
        })
        .unwrap();
    }
}
