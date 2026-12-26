//! Settings → Providers → Environment: what the user sets per agent. Also the
//! name/value rows shared with the MCP server form.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use crate::motion::Button;
use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    Sizable as _, button::ButtonVariants as _, h_flex, input::Escape, input::Input,
    input::InputEvent, input::InputState, switch::Switch, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement as _, ParentElement as _, SharedString, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_engine::{AppSettings, EnvMerge, EnvVar, merge_env_rows};

use super::managed_note;
use super::providers::EnvWrite;
use super::{Look, SettingsEvent, SettingsView, read_text, setting_row};
use crate::theme;
use gpui_kit::component::Disableable as _;

/// One editable `name = value` row.
pub(super) struct VarRow {
    name: Entity<InputState>,
    value: Entity<InputState>,
    sensitive: bool,
    /// The row has a saved, hidden value; leaving it blank keeps that.
    saved: bool,
    _saves: [Subscription; 2],
}

/// A provider's field is saved when it is left, as in T3 Code. Inputs of other
/// forms are not found among the providers', so nothing is saved for them.
fn watch(
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) -> Subscription {
    cx.subscribe_in(input, window, |this, input, event, window, cx| {
        if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
            this.commit_field(input, window, cx);
        }
    })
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
        let _saves = [watch(&name, window, cx), watch(&value, window, cx)];
        Self {
            name,
            value,
            sensitive: var.sensitive,
            saved,
            _saves,
        }
    }

    /// Takes over `var` as it is saved, in the same inputs so that the keyboard
    /// stays where it is.
    fn show(&mut self, var: &EnvVar, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.saved = var.sensitive && var.value.is_empty();
        self.sensitive = var.sensitive;
        for (input, text) in [(&self.name, &var.name), (&self.value, &var.value)] {
            if input.read(cx).value() != text.as_str() {
                let text = text.clone();
                input.update(cx, |state, cx| state.set_value(text, window, cx));
            }
        }
        let (masked, saved) = (var.sensitive, self.saved);
        self.value.update(cx, |state, cx| {
            state.set_masked(masked, window, cx);
            let hint = if saved {
                "Saved. Leave blank to keep it"
            } else {
                "Value"
            };
            state.set_placeholder(hint, window, cx);
        });
    }
}

impl VarRow {
    fn var(&self, cx: &App) -> EnvVar {
        let value = self.value.read(cx).value().to_string();
        EnvVar {
            name: self.name.read(cx).value().trim().to_owned(),
            keep_saved: self.saved && value.is_empty(),
            value,
            sensitive: self.sensitive,
            ..EnvVar::default()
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
            .map(|row| row.var(cx))
            .filter(|var| !var.name.is_empty() || !var.value.is_empty())
            .collect()
    }
}

/// The forms of one provider. While another one is shown, unsaved ones are kept
/// aside with what was typed, secrets included: in memory only.
pub(super) struct ProviderInstancePanel {
    pub(super) provider: Option<String>,
    pub(super) override_provider: Option<String>,
    pub(super) override_path: Entity<InputState>,
    pub(super) override_args: Entity<InputState>,
    pub(super) env: VarRows,
    pub(super) model: Entity<InputState>,
    pub(super) model_name: Entity<InputState>,
    pub(super) filter: Entity<InputState>,
    /// The fields for a new custom model are open.
    pub(super) adding: bool,
    /// The custom model whose name is being edited.
    pub(super) editing: Option<String>,
    /// `(id, name)` of the models the agent has of itself.
    pub(super) catalog: Vec<(String, String)>,
    compact: Entity<InputState>,
    pub(super) name: Entity<InputState>,
    pub(super) loaded: Loaded,
    _saves: Vec<Subscription>,
}

/// The saved values the forms were loaded with: "edited" is measured against
/// these, not against what is saved now.
#[derive(Default)]
pub(super) struct Loaded {
    pub(super) path: String,
    pub(super) args: String,
    env: Vec<EnvVar>,
    compact: String,
    pub(super) name: String,
    /// What the empty name field shows.
    pub(super) default_name: String,
}

/// Moves an input the user left alone to what is saved now.
fn follow(
    input: &Entity<InputState>,
    loaded: &mut String,
    saved: String,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) {
    if *loaded == saved {
        return;
    }
    if read_text(input, cx) == loaded.trim() {
        input.update(cx, |state, cx| state.set_value(saved.clone(), window, cx));
    }
    *loaded = saved;
}

impl ProviderInstancePanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx));
        let override_path =
            cx.new(|cx| InputState::new(window, cx).placeholder("Binary path (blank = default)"));
        let override_args =
            cx.new(|cx| InputState::new(window, cx).placeholder("Extra args (e.g. --verbose)"));
        let compact = cx.new(|cx| InputState::new(window, cx).placeholder("Agent default"));
        let mut _saves: Vec<Subscription> = [&name, &override_path, &override_args, &compact]
            .map(|input| watch(input, window, cx))
            .into();
        let model = cx.new(|cx| InputState::new(window, cx).placeholder("Model id"));
        let model_name =
            cx.new(|cx| InputState::new(window, cx).placeholder("Display name (optional)"));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter models"));
        for input in [&model, &model_name] {
            _saves.push(
                cx.subscribe_in(input, window, |this, _, event, window, cx| {
                    if !matches!(event, InputEvent::PressEnter { .. }) {
                        return;
                    }
                    if this.instance.editing.is_some() {
                        this.save_model_edit(window, cx);
                    } else {
                        this.save_custom_models(None, window, cx);
                    }
                }),
            );
        }
        _saves.push(cx.subscribe_in(&filter, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        }));
        Self {
            name,
            _saves,
            provider: None,
            override_provider: None,
            override_path,
            override_args,
            env: VarRows::default(),
            model,
            model_name,
            filter,
            adding: false,
            editing: None,
            catalog: Vec::new(),
            compact,
            loaded: Loaded::default(),
        }
    }
}

impl ProviderInstancePanel {
    /// Whether the binary path or the arguments were edited and not saved.
    fn override_typed(&self, cx: &App) -> bool {
        self.override_provider.is_some()
            && (read_text(&self.override_path, cx) != self.loaded.path.trim()
                || !read_text(&self.override_args, cx)
                    .split_whitespace()
                    .eq(self.loaded.args.split_whitespace()))
    }

    fn env_typed(&self, cx: &App) -> bool {
        let parts = |vars: &[EnvVar]| -> Vec<(String, String, bool)> {
            vars.iter()
                .map(|v| (v.name.clone(), v.value.clone(), v.sensitive))
                .collect()
        };
        parts(&self.env.read(cx)) != parts(&self.loaded.env)
    }

    /// Whether every variable typed can be saved: a half typed row waits.
    fn env_complete(&self, cx: &App) -> bool {
        self.env
            .read(cx)
            .iter()
            .all(|v| !v.name.is_empty() && (!v.sensitive || !v.value.is_empty() || v.keep_saved))
    }

    /// Whether a form holds something that is not saved yet.
    pub(super) fn typed(&self, cx: &App) -> bool {
        self.override_typed(cx)
            || self.provider.is_some() && read_text(&self.name, cx) != self.loaded.name
            || self.provider.is_some()
                && (!read_text(&self.model, cx).is_empty()
                    || !read_text(&self.model_name, cx).is_empty()
                    || self.env_typed(cx)
                    || read_text(&self.compact, cx) != self.loaded.compact)
    }
}

impl VarRows {
    #[cfg(test)]
    pub(super) fn focus_first(&self, window: &mut Window, cx: &mut Context<SettingsView>) {
        let value = self.0[0].value.clone();
        value.update(cx, |state, cx| state.focus(window, cx));
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Brings in what was saved elsewhere since the rows were loaded, by
    /// [`merge_env_rows`].
    fn rebase(
        &mut self,
        loaded: &[EnvVar],
        saved: &[EnvVar],
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) {
        let typed: Vec<EnvVar> = self.0.iter().map(|row| row.var(cx)).collect();
        let mut rows: Vec<Option<VarRow>> =
            std::mem::take(&mut self.0).into_iter().map(Some).collect();
        self.0 = merge_env_rows(loaded, &typed, saved)
            .into_iter()
            .filter_map(|from| match from {
                EnvMerge::Ours(ix) => rows[ix].take(),
                EnvMerge::Theirs(ix) => {
                    let var = &saved[ix];
                    let same = rows.iter().position(|row| {
                        row.as_ref()
                            .is_some_and(|r| r.name.read(cx).value().trim() == var.name)
                    });
                    match same.and_then(|at| rows[at].take()) {
                        Some(mut row) => {
                            row.show(var, window, cx);
                            Some(row)
                        }
                        None => Some(VarRow::new(var, true, window, cx)),
                    }
                }
            })
            .collect();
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
        let denied: HashSet<String> = self
            .instance
            .provider
            .iter()
            .filter(|_| set == RowSet::Provider)
            .flat_map(|scope| {
                perihelion_engine::account_denied(perihelion_engine::scope_provider(scope))
            })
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
                                        if set == RowSet::Provider {
                                            this.save_env_if_ready(window, cx);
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
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let rows = this.var_rows(set);
                                if ix < rows.0.len() {
                                    rows.0.remove(ix);
                                }
                                if set == RowSet::Provider {
                                    this.save_env_if_ready(window, cx);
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

    fn saved_env(&self, provider: &str) -> Vec<EnvVar> {
        self.settings.env_of(provider).1.to_vec()
    }

    fn saved_compact(&self) -> String {
        let window = self.settings.claude_auto_compact_window;
        window.map(|w| w.to_string()).unwrap_or_default()
    }

    fn saved_name(&self, scope: &str) -> String {
        self.settings.name_of(scope).unwrap_or_default().to_owned()
    }

    /// Saves what was typed in `input`, on the row it was typed for, which may
    /// no longer be the one shown.
    fn commit_field(
        &mut self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let holds = |f: &ProviderInstancePanel| {
            [&f.name, &f.override_path, &f.override_args, &f.compact].contains(&input)
                || f.env
                    .0
                    .iter()
                    .any(|r| r.name == *input || r.value == *input)
        };
        let mut forms = std::iter::once(&self.instance).chain(self.page.drafts.values());
        let Some(scope) = forms.find(|f| holds(f)).and_then(|f| f.provider.clone()) else {
            return;
        };
        if self.form_is_removed(&scope) {
            return;
        }
        let input = input.clone();
        self.with_forms(&scope, window, cx, |this, window, cx| {
            let forms = &this.instance;
            if forms.name == input {
                this.save_name(cx);
            } else if forms.compact == input {
                if read_text(&forms.compact, cx) != forms.loaded.compact {
                    this.save_compact_window(window, cx);
                }
            } else if forms.override_path == input || forms.override_args == input {
                if forms.override_typed(cx) {
                    this.save_override(window, cx);
                }
            } else {
                this.save_env_if_ready(window, cx);
            }
        });
    }

    /// Saves what the provider fields hold, for a close or quit that leaves no
    /// field to do it. Says what would still be lost.
    pub(crate) fn commit_forms(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<&'static str> {
        let shown = self.instance.provider.clone();
        let scopes: Vec<String> = shown
            .into_iter()
            .chain(self.page.drafts.keys().cloned())
            .collect();
        for scope in scopes {
            if self.form_is_removed(&scope) {
                continue;
            }
            self.with_forms(&scope, window, cx, |this, window, cx| {
                this.save_name(cx);
                if this.instance.override_typed(cx) {
                    this.save_override(window, cx);
                }
                if read_text(&this.instance.compact, cx) != this.instance.loaded.compact {
                    this.save_compact_window(window, cx);
                }
                this.save_env_if_ready(window, cx);
            });
        }
        if !self.page.saving_env.is_empty() {
            Some("Environment variables are still being saved.")
        } else if self.instance.typed(cx) || !self.page.drafts.is_empty() {
            Some("Text typed in Settings isn't saved and will be lost.")
        } else {
            None
        }
    }

    /// Each closes once the variables it stands for are written.
    pub(crate) fn env_writes(&self) -> Vec<async_channel::Receiver<()>> {
        let writes = self.page.saving_env.values();
        writes.map(|write| write.done.clone()).collect()
    }

    /// Runs `act` with the forms of `scope` as the shown ones.
    fn with_forms(
        &mut self,
        scope: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        if self.instance.provider.as_deref() == Some(scope) {
            return act(self, window, cx);
        }
        let Some(draft) = self.page.drafts.remove(scope) else {
            return;
        };
        let current = std::mem::replace(&mut self.instance, draft);
        let shown = self.page.loaded.replace(scope.to_owned());
        // The row on screen keeps its place while another one's forms stand in.
        let mut held = Some(current);
        if let (Some(id), Some(current)) = (&shown, held.take_if(|_| shown.is_some())) {
            self.page.drafts.insert(id.clone(), current);
        }
        act(self, window, cx);
        let current = held.or_else(|| shown.as_ref().and_then(|id| self.page.drafts.remove(id)));
        self.page.loaded = shown;
        if let Some(current) = current {
            let draft = std::mem::replace(&mut self.instance, current);
            if draft.typed(cx) {
                self.page.drafts.insert(scope.to_owned(), draft);
            }
        }
    }

    /// Leaves `text` in the display name of `scope`, the field still focused.
    #[cfg(test)]
    pub(crate) fn type_display_name(
        &mut self,
        scope: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab = crate::settings_view::SettingsTab::Providers;
        self.refresh_agents();
        self.show_provider(scope, cx);
        self.sync_provider_page(window, cx);
        self.instance.name.update(cx, |input, cx| {
            input.focus(window, cx);
            input.set_value(text, window, cx);
        });
    }

    /// Leaves a variable in the rows, its value still focused.
    #[cfg(test)]
    pub(crate) fn type_variable(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let var = EnvVar {
            name: name.into(),
            value: "typed".into(),
            ..EnvVar::default()
        };
        self.instance.env = VarRows::new(&[var], false, window, cx);
        let value = self.instance.env.0[0].value.clone();
        value.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Leaves `text` in the model id field, not added.
    #[cfg(test)]
    pub(crate) fn type_model_id(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.instance
            .model
            .update(cx, |input, cx| input.set_value(text, window, cx));
    }

    fn save_name(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.instance.provider.clone() else {
            return;
        };
        let typed = read_text(&self.instance.name, cx);
        if typed == self.instance.loaded.name {
            return;
        }
        match self.engine.set_instance_name(&scope, &typed) {
            Ok(_) => {
                self.notice = None;
                self.instance.loaded.name = typed;
                self.adopt_instances(cx);
                self.refresh_agents();
                cx.emit(SettingsEvent::ProvidersChanged);
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't save the name: {error}").into());
            }
        }
        cx.notify();
    }

    fn save_env_if_ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.instance.env_typed(cx) || !self.instance.env_complete(cx) {
            return;
        }
        self.save_instance_env(window, cx);
    }

    /// Escape in an edited field puts the saved text back; anywhere else it is
    /// left to close Settings.
    pub(super) fn restore_field(
        &mut self,
        _: &Escape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let forms = &self.instance;
        let loaded = &forms.loaded;
        let focused =
            |input: &Entity<InputState>| input.read(cx).focus_handle(cx).is_focused(window);
        if focused(&forms.filter) && !forms.filter.read(cx).value().is_empty() {
            let filter = forms.filter.clone();
            filter.update(cx, |state, cx| state.set_value("", window, cx));
            return cx.notify();
        }
        let open =
            forms.adding || forms.editing.is_some() || !forms.model.read(cx).value().is_empty();
        if open && (focused(&forms.model) || focused(&forms.model_name)) {
            return self.close_model_form(window, cx);
        }
        let mut fields = vec![
            (&forms.name, loaded.name.clone()),
            (&forms.override_path, loaded.path.clone()),
            (&forms.override_args, loaded.args.clone()),
            (&forms.compact, loaded.compact.clone()),
        ];
        for (ix, row) in forms.env.0.iter().enumerate() {
            let typed = row.name.read(cx).value();
            let named = loaded.env.iter().find(|v| v.name == typed.trim());
            let at = loaded.env.get(ix);
            fields.push((&row.name, at.map(|v| v.name.clone()).unwrap_or_default()));
            fields.push((
                &row.value,
                named.or(at).map(|v| v.value.clone()).unwrap_or_default(),
            ));
        }
        let focused = fields
            .into_iter()
            .find(|(input, _)| input.read(cx).focus_handle(cx).is_focused(window));
        match focused {
            Some((input, saved)) if input.read(cx).value() != saved.as_str() => {
                input.update(cx, |state, cx| state.set_value(saved, window, cx));
                cx.notify();
            }
            _ => cx.propagate(),
        }
    }

    /// What the agent behind `scope` offers of itself: the list it last
    /// reported there, then its built-in one.
    fn catalog_of(&self, scope: &str) -> Vec<(String, String)> {
        let provider = perihelion_engine::scope_provider(scope);
        let mut models = crate::workspace::kept_models(&self.engine, scope);
        let builtin = perihelion_acp::presets()
            .into_iter()
            .filter(|preset| preset.id == provider)
            .flat_map(|preset| preset.models)
            .map(|m| (m.id, m.label))
            .chain(
                self.custom_providers
                    .iter()
                    .filter(|c| c.id == provider)
                    .map(|c| (c.default_model.clone(), c.default_model.clone())),
            );
        for (id, name) in builtin {
            if id != "default" && !models.iter().any(|(known, _)| *known == id) {
                models.push((id, name));
            }
        }
        models
    }

    /// Loads the saved values of `provider` into the form.
    pub(super) fn select_instance(
        &mut self,
        provider: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vars = self.saved_env(provider);
        self.instance.env = VarRows::new(&vars, true, window, cx);
        self.instance.loaded.env = vars;
        self.instance.provider = Some(provider.to_owned());
        self.instance.catalog = self.catalog_of(provider);
        let hint = super::provider_models::id_hint(perihelion_engine::scope_provider(provider));
        self.instance
            .model
            .update(cx, |s, cx| s.set_placeholder(hint, window, cx));
        let name = self.saved_name(provider);
        self.instance.loaded.name.clone_from(&name);
        self.instance
            .name
            .update(cx, |s, cx| s.set_value(name, window, cx));
        let compact = self.saved_compact();
        self.instance.loaded.compact.clone_from(&compact);
        self.instance
            .compact
            .update(cx, |s, cx| s.set_value(compact, window, cx));
        cx.notify();
    }

    /// Shows the variables of `provider` as just saved, also in forms that
    /// were put aside while the save ran. `submitted` are the rows that save
    /// took: what was typed since stays.
    fn reload_env(
        &mut self,
        provider: &str,
        submitted: &[EnvVar],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vars = self.saved_env(provider);
        let forms = if self.instance.provider.as_deref() == Some(provider) {
            Some(&mut self.instance)
        } else {
            self.page.drafts.get_mut(provider)
        };
        if let Some(forms) = forms {
            forms.env.rebase(submitted, &vars, window, cx);
            forms.loaded.env = vars;
        }
        if self.page.drafts.get(provider).is_some_and(|d| !d.typed(cx)) {
            self.page.drafts.remove(provider);
        }
    }

    /// Takes what was saved elsewhere into the settings and the forms the user
    /// did not edit, so that a save here does not put old values back.
    pub(super) fn catch_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(latest) = self.engine.settings() {
            self.settings =
                perihelion_engine::merge_settings(&self.saved_settings, &self.settings, &latest);
            self.saved_settings = latest;
        }
        self.rebase_forms(window, cx);
    }

    /// Moves the shown forms from the values they were loaded with to the
    /// settings as they are now, keeping what the user typed.
    pub(super) fn rebase_forms(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.instance.override_provider.clone() {
            let (path, args) = self.saved_override(&id);
            let forms = &mut self.instance;
            follow(
                &forms.override_path,
                &mut forms.loaded.path,
                path,
                window,
                cx,
            );
            follow(
                &forms.override_args,
                &mut forms.loaded.args,
                args,
                window,
                cx,
            );
        }
        if let Some(id) = self.instance.provider.clone() {
            let name = self.saved_name(&id);
            let forms = &mut self.instance;
            follow(&forms.name, &mut forms.loaded.name, name, window, cx);
            let saved = self.saved_env(&id);
            let compact = self.saved_compact();
            let forms = &mut self.instance;
            if forms.loaded.env != saved {
                forms.env.rebase(&forms.loaded.env, &saved, window, cx);
                forms.loaded.env = saved;
            }
            follow(
                &forms.compact,
                &mut forms.loaded.compact,
                compact,
                window,
                cx,
            );
        }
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
        let queued = self.page.saving_env.get(&provider);
        if queued.is_some_and(|write| write.rows == self.instance.env.read(cx)) {
            return;
        }
        self.catch_up(window, cx);
        // What the rows are an edit of: the engine applies only that edit.
        let loaded = self.instance.loaded.env.clone();
        let rows = self.instance.env.read(cx);
        let engine = self.engine.clone();
        let id = provider.clone();
        let submitted = rows.clone();
        let (running, done) = async_channel::bounded::<()>(1);
        let then_base = Arc::new(OnceLock::new());
        let before = self.page.saving_env.insert(
            provider.clone(),
            EnvWrite {
                done,
                rows: rows.clone(),
                then_base: then_base.clone(),
            },
        );
        // Started here: on a quit nothing polls the task below any more.
        let queued = then_base.clone();
        let write = cx.background_spawn(async move {
            let _running = running;
            let base = match before {
                Some(before) => {
                    let _ = before.done.recv().await;
                    before.then_base.get().cloned().unwrap_or(loaded)
                }
                None => loaded,
            };
            let result = engine.merge_provider_env(&id, &base, rows.clone());
            let _ = queued.set(if result.is_ok() { rows } else { base });
            result
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = write.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let last = this.page.saving_env.get(&provider);
                if last.is_some_and(|write| Arc::ptr_eq(&write.then_base, &then_base)) {
                    this.page.saving_env.remove(&provider);
                }
                match result {
                    Ok(saved) => {
                        let vars = saved.provider_env;
                        this.adopt_saved(|s| s.provider_env.clone_from(&vars), cx);
                        // They can name another sign-in.
                        this.probe_provider(perihelion_engine::scope_provider(&provider), cx);
                        this.notice = None;
                        this.status = Some("Environment saved. New agent sessions use it.".into());
                        this.reload_env(&provider, &submitted, window, cx);
                    }
                    Err(error) => {
                        this.status = None;
                        this.notice = Some(error.to_string().into());
                        // It can be refused because the provider is gone.
                        this.refresh_agents();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Saves the selected agent's own model ids, adding the typed one or
    /// dropping `remove`.
    pub(super) fn save_custom_models(
        &mut self,
        remove: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = self.instance.provider.clone() else {
            return;
        };
        self.catch_up(window, cx);
        let mut models = self.settings.custom_models_of(&provider).to_vec();
        let typed = read_text(&self.instance.model, cx);
        let name = read_text(&self.instance.model_name, cx);
        match remove {
            Some(id) => models.retain(|m| m != id),
            None => {
                if let Some(problem) = self.model_id_problem(&provider, &typed) {
                    self.notice = Some(problem.into());
                    cx.notify();
                    return;
                }
                models.push(typed.clone());
            }
        }
        match self.engine.set_custom_models(&provider, models) {
            Ok(saved) => {
                let all = saved.custom_models;
                self.adopt_saved(|s| s.custom_models.clone_from(&all), cx);
                self.notice = None;
                if remove.is_none() {
                    self.close_model_form(window, cx);
                    if !name.is_empty() && name != typed {
                        let named = self.engine.set_instance(&provider, |i| {
                            i.model_names.insert(typed, name);
                        });
                        if let Err(error) = named {
                            self.notice =
                                Some(format!("Couldn't save the model's name: {error}").into());
                        }
                    }
                }
                self.adopt_instances(cx);
                self.refresh_agents();
                cx.emit(SettingsEvent::ProvidersChanged);
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't save the model: {error}").into());
                self.refresh_agents();
            }
        }
        cx.notify();
    }

    fn save_compact_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.catch_up(window, cx);
        let typed = self
            .instance
            .compact
            .read(cx)
            .value()
            .replace([',', '_', ' '], "");
        let tokens = match typed.as_str() {
            "" => Ok(None),
            text => text.parse().map(Some),
        };
        let result = match tokens {
            Ok(tokens) => self.engine.set_claude_auto_compact_window(tokens),
            Err(_) => Err(perihelion_engine::Error::Invalid(
                "Enter the window as a number of tokens.".into(),
            )),
        };
        match result {
            Ok(saved) => {
                let tokens = saved.claude_auto_compact_window;
                self.adopt_saved(|s| s.claude_auto_compact_window = tokens, cx);
                let text = self.saved_compact();
                self.instance.loaded.compact.clone_from(&text);
                self.instance
                    .compact
                    .update(cx, |s, cx| s.set_value(text, window, cx));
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

    pub(super) fn render_compact_window(&self, look: &Look) -> AnyElement {
        let locked = self.locked_by(&["claude_auto_compact_window"]);
        let control = div().id("compact-window").test_support().w(px(140.)).child(
            Input::new(&self.instance.compact)
                .aria_label("Auto-compact window in tokens")
                .px_3()
                .h(theme::layout::input_h())
                .disabled(locked.is_some()),
        );
        let control = managed_note(locked, control);
        setting_row(
            look,
            "Auto-compact after",
            Some("Claude compacts a conversation as it nears this many tokens, from 100,000 to 1,000,000. Empty keeps its default.".into()),
            control,
        )
    }

    /// Skills hidden from the composer's `$` picker, to bring back.
    pub(super) fn render_hidden_skills(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let skills =
            v_flex()
                .gap_2()
                .min_w(px(200.))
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
                                .disabled(self.locked_by(&["hidden_skills"]).is_some())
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
                                            this.notice = Some(
                                                format!("Couldn't show the skill: {error}").into(),
                                            )
                                        }
                                    }
                                    cx.notify();
                                })),
                        )
                }));
        setting_row(
            look,
            "Hidden skills",
            Some("Left out of Perihelion's pickers. The agent still has them.".into()),
            skills,
        )
    }

    pub(super) fn render_environment(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let hint = "Variables are added when the agent starts. Sensitive values are kept in the macOS Keychain and are not shown again.";
        let waits = !self.instance.env_complete(cx) && self.instance.env_typed(cx);
        v_flex()
            .gap_3()
            .px_4()
            .py_3()
            .child(div().text_xs().text_color(look.muted).child(hint))
            .child(self.render_var_rows(
                RowSet::Provider,
                &self.instance.env,
                "Add variable",
                false,
                look,
                cx,
            ))
            .when(waits, |section| {
                section.child(
                    div()
                        .text_xs()
                        .text_color(look.muted)
                        .child("Not saved yet: each variable needs a name and a value."),
                )
            })
            .children(self.removed_reason(look))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, px, size};
    use perihelion_engine::Engine;

    #[gpui_kit::test]
    fn a_sensitive_row_is_saved_without_its_value(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = perihelion_engine::Engine::in_memory(data.path()).unwrap();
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

    /// Settings on `provider`'s page, with no vendor CLI probed.
    fn on_page(
        provider: &str,
        cx: &mut gpui_kit::TestAppContext,
    ) -> (
        tempfile::TempDir,
        Engine,
        Entity<SettingsView>,
        gpui_kit::AnyWindowHandle,
    ) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(1200.), px(800.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                this.refresh_agents();
                this.show_provider(provider, cx);
                this.sync_provider_page(window, cx);
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        (data, engine, view.unwrap(), frame.into())
    }

    fn plain(name: &str) -> EnvVar {
        EnvVar {
            name: name.into(),
            value: "1".into(),
            ..EnvVar::default()
        }
    }

    fn names(vars: &[EnvVar]) -> Vec<&str> {
        let mut names: Vec<&str> = vars.iter().map(|v| v.name.as_str()).collect();
        names.sort_unstable();
        names
    }

    #[gpui_kit::test]
    fn a_kept_form_does_not_delete_what_was_saved_elsewhere(cx: &mut gpui_kit::TestAppContext) {
        let (_data, engine, view, window) = on_page("codex", cx);
        engine
            .set_provider_env("codex", vec![plain("THEIRS")])
            .unwrap();
        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| {
                // Kept for other text: the untouched forms show the new values.
                this.resume(None, false, window, cx);
                this.sync_provider_page(window, cx);
                assert_eq!(names(&this.instance.env.read(cx)), ["THEIRS"]);
                assert!(!this.instance.typed(cx));

                // The user drops one row and adds one; another window adds more.
                this.instance.env = VarRows::new(&[plain("MINE")], false, window, cx);
                this.instance
                    .override_args
                    .update(cx, |s, cx| s.set_value("--mine", window, cx));
            });
        })
        .unwrap();
        engine
            .set_provider_env("codex", vec![plain("THEIRS"), plain("LATER")])
            .unwrap();
        engine
            .update_settings(|s| {
                s.provider_overrides
                    .push(perihelion_engine::ProviderOverride {
                        provider_id: "codex".into(),
                        binary_path: Some("/opt/theirs".into()),
                        extra_args: Vec::new(),
                    });
            })
            .unwrap();
        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| {
                this.save_instance_env(window, cx);
                this.save_override(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let saved = engine.settings().unwrap();
        assert_eq!(names(&saved.provider_env["codex"]), ["LATER", "MINE"]);
        let over = &saved.provider_overrides[0];
        assert_eq!(over.binary_path.as_deref(), Some("/opt/theirs"));
        assert_eq!(over.extra_args, ["--mine"]);
    }

    #[gpui_kit::test]
    fn a_row_typed_while_the_environment_saves_stays(cx: &mut gpui_kit::TestAppContext) {
        let (_data, engine, view, window) = on_page("codex", cx);
        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| {
                let mut secret = plain("KEY");
                secret.value = "sk-typed".into();
                secret.sensitive = true;
                this.instance.env = VarRows::new(&[secret.clone()], false, window, cx);
                this.save_instance_env(window, cx);
                // Added while the Keychain asks, and not left yet.
                this.instance.env = VarRows::new(&[secret, plain("MEANWHILE")], false, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, _, app| {
            let this = view.read(app);
            let rows = this.instance.env.read(app);
            assert_eq!(names(&rows), ["KEY", "MEANWHILE"]);
            // The saved secret is not shown again.
            assert!(rows.iter().all(|v| v.value != "sk-typed"));
            assert!(this.instance.typed(app));
            assert!(this.page.saving_env.is_empty());
        })
        .unwrap();
        assert_eq!(
            names(&engine.settings().unwrap().provider_env["codex"]),
            ["KEY"]
        );
    }

    #[gpui_kit::test]
    fn a_save_keeps_what_is_saved_elsewhere_while_it_runs(cx: &mut gpui_kit::TestAppContext) {
        let (_data, engine, view, window) = on_page("codex", cx);
        engine
            .set_provider_env("codex", vec![plain("KEPT"), plain("DROPPED")])
            .unwrap();
        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| {
                this.catch_up(window, cx);
                let rows = [plain("KEPT"), plain("ADDED")];
                this.instance.env = VarRows::new(&rows, false, window, cx);
                this.save_instance_env(window, cx);
            });
        })
        .unwrap();
        // Another window saves after the click, before the write.
        let theirs = vec![plain("KEPT"), plain("DROPPED"), plain("LATER")];
        engine.set_provider_env("codex", theirs).unwrap();
        cx.run_until_parked();
        let saved = engine.settings().unwrap();
        assert_eq!(
            names(&saved.provider_env["codex"]),
            ["ADDED", "KEPT", "LATER"]
        );
        cx.update_window(window, |_, _, app| {
            let this = view.read(app);
            assert_eq!(
                names(&this.instance.env.read(app)),
                ["ADDED", "KEPT", "LATER"]
            );
            assert!(!this.instance.typed(app));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_override_that_failed_to_save_stays_unsaved(cx: &mut gpui_kit::TestAppContext) {
        let (_data, engine, view, window) = on_page("codex", cx);
        let save = |json: &str| engine.store().set_setting("app_settings", json).unwrap();
        let good = serde_json::to_string(&engine.settings().unwrap()).unwrap();
        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| {
                this.instance
                    .override_args
                    .update(cx, |s, cx| s.set_value("--mine", window, cx));
                // The write fails.
                save("not json");
                this.save_override(window, cx);
                assert!(this.notice.is_some());

                save(&good);
                this.catch_up(window, cx);
                assert_eq!(read_text(&this.instance.override_args, cx), "--mine");
                assert!(this.instance.typed(cx));
                assert!(this.settings.provider_overrides.is_empty());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_display_name_is_saved_when_the_field_is_left_and_empty_is_the_default(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        let (_data, engine, view, window) = on_page("codex", cx);
        let label = || {
            let agents = engine.workspace_agents();
            agents.into_iter().find(|a| a.id == "codex").unwrap().label
        };
        cx.update(|app| {
            view.update(app, |this, cx| {
                this.tab = crate::settings_view::SettingsTab::Providers;
                cx.notify();
            })
        });
        let default = label();
        // Focus changes are only told to a window in front.
        cx.update_window(window, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        for (typed, shown) in [("  Work  ", "Work"), ("", default.as_str())] {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                let input = view.read(app).instance.name.clone();
                input.update(app, |state, cx| {
                    state.focus(window, cx);
                    state.set_value(typed, window, cx);
                });
                window.render_frame(app);
                assert_eq!(label(), if typed.is_empty() { "Work" } else { &default });
                window.blur(app);
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(label(), shown);
        }
        assert!(engine.settings().unwrap().instances.is_empty());

        // Picking another row leaves the field too.
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let input = view.read(app).instance.name.clone();
            input.update(app, |state, cx| {
                state.focus(window, cx);
                state.set_value("Kept", window, cx);
            });
            window.render_frame(app);
            window.click("provider-row-claude-code", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| window.render_frame(app))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(label(), "Kept");
    }

    #[gpui_kit::test]
    fn leaving_a_field_saves_it_and_escape_restores_it(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let (_data, engine, view, window) = on_page("codex", cx);
        cx.update(|app| {
            view.update(app, |this, cx| {
                this.tab = crate::settings_view::SettingsTab::Providers;
                cx.notify();
            })
        });
        cx.update_window(window, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        let saved_args = || {
            let settings = engine.settings().unwrap();
            settings.override_of("codex").map(|o| o.extra_args.clone())
        };
        let typed =
            |text: &'static str, key: Option<&'static str>, cx: &mut gpui_kit::TestAppContext| {
                cx.update_window(window, |_, window, app| {
                    window.render_frame(app);
                    let input = view.read(app).instance.override_args.clone();
                    input.update(app, |state, cx| {
                        state.focus(window, cx);
                        state.set_value(text, window, cx);
                    });
                    window.render_frame(app);
                    if let Some(key) = key {
                        window.press(key, app);
                    }
                    window.render_frame(app);
                    read_text(&input, app)
                })
                .unwrap()
            };
        typed("--one", Some("enter"), cx);
        cx.run_until_parked();
        assert_eq!(saved_args(), Some(vec!["--one".to_owned()]));
        assert_eq!(typed("--two", Some("escape"), cx), "--one");
        // Emptied is the default again.
        typed("", Some("enter"), cx);
        cx.run_until_parked();
        assert_eq!(saved_args(), None);
    }

    #[gpui_kit::test]
    fn a_typed_model_id_stays_with_its_provider(cx: &mut gpui_kit::TestAppContext) {
        let (_data, engine, view, window) = on_page("codex", cx);
        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| {
                this.instance
                    .model
                    .update(cx, |s, cx| s.set_value("codex-only", window, cx));
                this.show_provider("claude-code", cx);
                this.sync_provider_page(window, cx);
                this.save_custom_models(None, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let models = engine.settings().unwrap().custom_models;
        assert!(!models.values().flatten().any(|m| m == "codex-only"));
        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| {
                this.show_provider("codex", cx);
                this.sync_provider_page(window, cx);
                assert_eq!(read_text(&this.instance.model, cx), "codex-only");
            });
        })
        .unwrap();
    }
}
