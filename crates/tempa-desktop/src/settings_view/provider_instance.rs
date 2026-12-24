//! Settings → Providers → Environment: what the user sets per agent. Also the
//! name/value rows shared with the MCP server form.

use std::collections::HashSet;

use crate::motion::Button;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Sizable as _, button::ButtonVariants as _, h_flex, input::Input,
    input::InputState, switch::Switch, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use tempa_engine::{AppSettings, EnvVar};

use super::{Look, SettingsEvent, SettingsView, disclosure, read_text};
use crate::theme;

/// One editable `name = value` row.
pub(super) struct VarRow {
    name: Entity<InputState>,
    value: Entity<InputState>,
    sensitive: bool,
    /// The row has a saved, hidden value; leaving it blank keeps that.
    saved: bool,
}

/// An editable list of environment variables or headers.
#[derive(Default)]
pub(super) struct VarRows(Vec<VarRow>);

/// Which list a row button acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowSet {
    Provider,
    McpEnv,
    McpHeaders,
}

impl VarRow {
    /// `stored`: an empty sensitive value already has a saved one.
    fn new(
        var: &EnvVar,
        stored: bool,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Self {
        let saved = stored && var.sensitive && var.value.is_empty();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(if saved {
                    "Saved. Leave blank to keep it"
                } else {
                    "Value"
                })
                .masked(var.sensitive)
        });
        let (text_name, text_value) = (var.name.clone(), var.value.clone());
        name.update(cx, |state, cx| state.set_value(text_name, window, cx));
        value.update(cx, |state, cx| state.set_value(text_value, window, cx));
        Self {
            name,
            value,
            sensitive: var.sensitive,
            saved,
        }
    }
}

impl VarRows {
    pub(super) fn new(
        vars: &[EnvVar],
        stored: bool,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Self {
        Self(
            vars.iter()
                .map(|v| VarRow::new(v, stored, window, cx))
                .collect(),
        )
    }

    /// The rows as typed. Wholly blank rows are left out.
    pub(super) fn read(&self, cx: &App) -> Vec<EnvVar> {
        self.0
            .iter()
            .map(|row| {
                let value = row.value.read(cx).value().to_string();
                EnvVar {
                    name: row.name.read(cx).value().trim().to_owned(),
                    keep_saved: row.saved && value.is_empty(),
                    value,
                    sensitive: row.sensitive,
                    ..EnvVar::default()
                }
            })
            .filter(|var| !var.name.is_empty() || !var.value.is_empty())
            .collect()
    }
}

/// State of the per-agent disclosure.
pub(super) struct ProviderInstancePanel {
    pub(super) open: bool,
    provider: Option<String>,
    pub(super) env: VarRows,
    model: Entity<InputState>,
    compact: Entity<InputState>,
}

impl ProviderInstancePanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        Self {
            open: false,
            provider: None,
            env: VarRows::default(),
            model: cx.new(|cx| InputState::new(window, cx).placeholder("Model id")),
            compact: cx.new(|cx| InputState::new(window, cx).placeholder("Agent default")),
        }
    }
}

impl ProviderInstancePanel {
    /// Whether an agent's values are on screen, or a model id was typed.
    pub(super) fn in_use(&self, cx: &App) -> bool {
        self.provider.is_some() || !read_text(&self.model, cx).is_empty()
    }
}

impl VarRows {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl SettingsView {
    pub(super) fn var_rows(&mut self, set: RowSet) -> &mut VarRows {
        match set {
            RowSet::Provider => &mut self.instance.env,
            RowSet::McpEnv => &mut self.mcp.env,
            RowSet::McpHeaders => &mut self.mcp.headers,
        }
    }

    /// The rows of `set` with their sensitive switches, and an add button.
    /// `lock_sensitive` rows are always secret, as header values are.
    pub(super) fn render_var_rows(
        &self,
        set: RowSet,
        rows: &VarRows,
        add_label: &'static str,
        lock_sensitive: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("{set:?}").to_lowercase();
        // Names the engine never gives a named account.
        let denied: HashSet<&str> = self
            .instance
            .provider
            .iter()
            .filter(|_| set == RowSet::Provider)
            .flat_map(|provider| tempa_acp::named_account_denied(provider))
            .collect();
        let lines: Vec<AnyElement> = rows
            .0
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let name = row.name.read(cx).value().trim().to_owned();
                let line = h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&row.name)
                                .aria_label(format!("Name {}", ix + 1))
                                .px_3()
                                .h(theme::layout::input_h()),
                        ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&row.value)
                                .aria_label(format!("Value {}", ix + 1))
                                .px_3()
                                .h(theme::layout::input_h()),
                        ),
                    )
                    .when(!lock_sensitive, |line| {
                        line.child(div().text_xs().text_color(look.muted).child("Sensitive"))
                            .child(
                                Switch::new(SharedString::from(format!("{id}-secret-{ix}")))
                                    .accessibility_label(format!("Mark row {} sensitive", ix + 1))
                                    .checked(row.sensitive)
                                    .on_click(cx.listener(move |this, on: &bool, window, cx| {
                                        let on = *on;
                                        if let Some(row) = this.var_rows(set).0.get_mut(ix) {
                                            row.sensitive = on;
                                            row.value.clone().update(cx, |state, cx| {
                                                state.set_masked(on, window, cx)
                                            });
                                        }
                                        cx.notify();
                                    })),
                            )
                    })
                    .child(
                        Button::new(SharedString::from(format!("{id}-remove-{ix}")))
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .accessibility_label(format!("Remove row {}", ix + 1))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let rows = this.var_rows(set);
                                if ix < rows.0.len() {
                                    rows.0.remove(ix);
                                }
                                cx.notify();
                            })),
                    );
                v_flex()
                    .gap_1()
                    .child(line)
                    .when(denied.contains(name.as_str()), |col| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(look.muted)
                                .child("Not used when a named account is selected."),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        v_flex()
            .gap_2()
            .children(lines)
            .child(
                h_flex().child(
                    Button::new(SharedString::from(format!("{id}-add")))
                        .outline()
                        .small()
                        .icon(IconName::Plus)
                        .label(add_label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let blank = EnvVar {
                                sensitive: true,
                                ..EnvVar::default()
                            };
                            let row = VarRow::new(&blank, false, window, cx);
                            this.var_rows(set).0.push(row);
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    /// Loads the saved values of `provider` into the form.
    pub(super) fn select_instance(
        &mut self,
        provider: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vars = self
            .settings
            .provider_env
            .get(provider)
            .cloned()
            .unwrap_or_default();
        self.instance.env = VarRows::new(&vars, true, window, cx);
        self.instance.provider = Some(provider.to_owned());
        let window_text = self
            .settings
            .claude_auto_compact_window
            .map(|w| w.to_string())
            .unwrap_or_default();
        self.instance
            .compact
            .update(cx, |s, cx| s.set_value(window_text, window, cx));
        cx.notify();
    }

    /// Takes over what an engine call already saved, so this view and the chat
    /// keep the same copy.
    pub(super) fn adopt_saved(
        &mut self,
        change: impl Fn(&mut AppSettings),
        cx: &mut Context<Self>,
    ) {
        change(&mut self.settings);
        change(&mut self.saved_settings);
        cx.emit(SettingsEvent::SettingsChanged(Box::new(
            self.settings.clone(),
        )));
    }

    /// Writes the variables off the UI thread: the Keychain may ask first.
    fn save_instance_env(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self.instance.provider.clone() else {
            return;
        };
        let rows = self.instance.env.read(cx);
        let engine = self.engine.clone();
        let id = provider.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.set_provider_env(&id, rows) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(saved) => {
                        let vars = saved.provider_env;
                        this.adopt_saved(|s| s.provider_env.clone_from(&vars), cx);
                        // They can name another sign-in.
                        this.probe_provider(&provider, cx);
                        this.notice = None;
                        this.status = Some("Environment saved. New agent sessions use it.".into());
                        if this.instance.provider.as_deref() == Some(provider.as_str()) {
                            this.select_instance(&provider, window, cx);
                        }
                    }
                    Err(error) => {
                        this.status = None;
                        this.notice = Some(error.to_string().into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Saves the selected agent's own model ids, adding the typed one or
    /// dropping `remove`.
    fn save_custom_models(
        &mut self,
        remove: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = self.instance.provider.clone() else {
            return;
        };
        let mut models = self
            .settings
            .custom_models
            .get(&provider)
            .cloned()
            .unwrap_or_default();
        match remove {
            Some(id) => models.retain(|m| m != id),
            None => models.push(self.instance.model.read(cx).value().to_string()),
        }
        match self.engine.set_custom_models(&provider, models) {
            Ok(saved) => {
                if remove.is_none() {
                    self.instance
                        .model
                        .update(cx, |s, cx| s.set_value("", window, cx));
                }
                let all = saved.custom_models;
                self.adopt_saved(|s| s.custom_models.clone_from(&all), cx);
                self.notice = None;
                self.refresh_agents();
                cx.emit(SettingsEvent::ProvidersChanged);
            }
            Err(error) => self.notice = Some(format!("Couldn't save the model: {error}").into()),
        }
        cx.notify();
    }

    fn render_custom_models(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let models = self
            .instance
            .provider
            .as_ref()
            .and_then(|p| self.settings.custom_models.get(p));
        v_flex()
            .gap_2()
            .child(div().text_sm().child("Custom models"))
            .child(
                div().text_xs().text_color(look.muted).child(
                    "Add a model id the agent does not list. It appears in the model picker.",
                ),
            )
            .children(models.into_iter().flatten().enumerate().map(|(ix, model)| {
                let id = model.clone();
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_family(look.mono.clone())
                            .child(model.clone()),
                    )
                    .child(
                        Button::new(SharedString::from(format!("custom-model-remove-{ix}")))
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .accessibility_label(format!("Remove model {model}"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.save_custom_models(Some(&id), window, cx)
                            })),
                    )
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.instance.model)
                                .aria_label("Custom model id")
                                .px_3()
                                .h(theme::layout::input_h()),
                        ),
                    )
                    .child(
                        Button::new("custom-model-add")
                            .outline()
                            .small()
                            .label("Add custom model")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_custom_models(None, window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn save_compact_window(&mut self, cx: &mut Context<Self>) {
        let typed = self
            .instance
            .compact
            .read(cx)
            .value()
            .replace([',', '_', ' '], "");
        let window = match typed.as_str() {
            "" => Ok(None),
            text => text.parse().map(Some),
        };
        let result = match window {
            Ok(window) => self.engine.set_claude_auto_compact_window(window),
            Err(_) => Err(tempa_engine::Error::Invalid(
                "Enter the window as a number of tokens.".into(),
            )),
        };
        match result {
            Ok(saved) => {
                let window = saved.claude_auto_compact_window;
                self.adopt_saved(|s| s.claude_auto_compact_window = window, cx);
                self.notice = None;
                self.status = Some("Auto-compact saved. New agent sessions use it.".into());
            }
            Err(error) => {
                self.status = None;
                self.notice = Some(error.to_string().into());
            }
        }
        cx.notify();
    }

    fn render_compact_window(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_2()
            .child(div().text_sm().child("Auto-compact window"))
            .child(div().text_xs().text_color(look.muted).child(
                "Claude compacts a conversation as it nears this many tokens, from 100,000 to 1,000,000. Empty keeps its default.",
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.instance.compact)
                                .aria_label("Auto-compact window in tokens")
                                .px_3()
                                .h(theme::layout::input_h()),
                        ),
                    )
                    .child(
                        Button::new("compact-window-save")
                            .outline()
                            .small()
                            .label("Save window")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.save_compact_window(cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Skills hidden from the composer's `$` picker, to bring back.
    fn render_hidden_skills(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_2()
            .child(div().text_sm().child("Hidden skills"))
            .child(
                div()
                    .text_xs()
                    .text_color(look.muted)
                    .child("Left out of Tempa's pickers. The agent still has them."),
            )
            .children(self.settings.hidden_skills.iter().map(|name| {
                let shown = name.clone();
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_family(look.mono.clone())
                            .child(name.clone()),
                    )
                    .child(
                        Button::new(SharedString::from(format!("skill-show-{name}")))
                            .outline()
                            .small()
                            .label("Show")
                            .accessibility_label(format!("Show the skill {name}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                match this.engine.set_skill_hidden(&shown, false) {
                                    Ok(saved) => {
                                        let hidden = saved.hidden_skills;
                                        this.adopt_saved(
                                            |s| s.hidden_skills.clone_from(&hidden),
                                            cx,
                                        );
                                        this.notice = None;
                                    }
                                    Err(error) => {
                                        this.notice =
                                            Some(format!("Couldn't show the skill: {error}").into())
                                    }
                                }
                                cx.notify();
                            })),
                    )
            }))
            .into_any_element()
    }

    pub(super) fn render_provider_instance(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let changed: std::collections::BTreeSet<&String> = self
            .settings
            .provider_env
            .keys()
            .chain(self.settings.custom_models.keys())
            .collect();
        let badge =
            (!changed.is_empty()).then(|| SharedString::from(format!("{} set", changed.len())));
        disclosure(
            "toggle-provider-environment",
            "Environment & models",
            badge,
            self.instance.open,
            |this, _| this.instance.open = !this.instance.open,
            |cx| {
                let selected = self.instance.provider.as_deref();
                let chips: Vec<AnyElement> = self
                    .agents
                    .iter()
                    .filter(|a| !a.offline)
                    .map(|agent| {
                        let id = agent.id.clone();
                        let on = selected == Some(id.as_str());
                        Button::new(SharedString::from(format!("instance-{id}")))
                            .small()
                            .label(agent.label.clone())
                            .when(on, |b| b.primary())
                            .when(!on, |b| b.outline())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_instance(&id, window, cx)
                            }))
                            .into_any_element()
                    })
                    .collect();
                let hint = "Variables are added when the agent starts. Sensitive values are kept in the macOS Keychain and are not shown again.";
                v_flex()
                    .gap_3()
                    .child(div().text_xs().text_color(look.muted).child(hint))
                    .child(h_flex().gap_1().flex_wrap().children(chips))
                    .when(selected.is_some(), |body| {
                        body.child(self.render_var_rows(
                            RowSet::Provider,
                            &self.instance.env,
                            "Add variable",
                            false,
                            look,
                            cx,
                        ))
                        .child(
                            h_flex().child(
                                Button::new("instance-env-save")
                                    .primary()
                                    .small()
                                    .label("Save environment")
                                    .disabled(selected.is_none())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_instance_env(window, cx)
                                    })),
                            ),
                        )
                        .child(self.render_custom_models(look, cx))
                    })
                    .when(selected == Some("claude-code"), |body| {
                        body.child(self.render_compact_window(look, cx))
                    })
                    .when(!self.settings.hidden_skills.is_empty(), |body| {
                        body.child(self.render_hidden_skills(look, cx))
                    })
                    .into_any_element()
            },
            look,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, px, size};

    #[gpui_kit::test]
    fn a_sensitive_row_is_saved_without_its_value(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = tempa_engine::Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(1000.), px(720.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |this, cx| {
                this.select_instance("codex", window, cx);
                let typed = EnvVar {
                    name: "API_KEY".into(),
                    value: "sk-typed".into(),
                    sensitive: true,
                    ..EnvVar::default()
                };
                this.instance.env = VarRows::new(&[typed], false, window, cx);
                this.save_instance_env(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, app| {
            let this = view.read(app);
            assert_eq!(this.notice, None);
            let saved = &this.settings.provider_env["codex"];
            assert_eq!((saved[0].value.as_str(), saved[0].sensitive), ("", true));
            // The reloaded row is blank: the value is never shown again.
            assert_eq!(this.instance.env.read(app)[0].value, "");
        })
        .unwrap();
    }
}
