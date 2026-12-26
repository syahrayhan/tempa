//! Settings → Providers → Models: what the model picker offers for one
//! instance, laid out like T3 Code's.

use crate::motion::Button;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, button::ButtonVariants as _,
    h_flex, input::Input, switch::Switch, v_flex,
};
use gpui_kit::{
    AnyElement, Context, IntoElement as _, ParentElement as _, SharedString, Styled as _, Window,
    div, prelude::FluentBuilder as _,
};
use perihelion_engine::InstanceSettings;

use super::{Look, SettingsEvent, SettingsView, read_text};
use crate::theme;

/// The longest model id T3 Code takes.
const MAX_ID: usize = 256;
/// The filter shows once the list is longer than this.
const FILTER_FROM: usize = 8;

/// One model of an instance.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Model {
    id: String,
    name: String,
    custom: bool,
}

/// The models in the order they are listed: favorites, then the others shown,
/// then the hidden ones.
#[derive(Default)]
struct Listing {
    favorites: Vec<Model>,
    shown: Vec<Model>,
    hidden: Vec<Model>,
}

impl Listing {
    fn all(&self) -> impl Iterator<Item = &Model> {
        self.favorites.iter().chain(&self.shown).chain(&self.hidden)
    }
}

/// What the empty Model ID field shows.
pub(super) fn id_hint(provider: &str) -> &'static str {
    match provider {
        "codex" => "gpt-6.7-codex-ultra-preview",
        "claude-code" => "claude-sonnet-5",
        "cursor" => "claude-sonnet-4-6",
        "opencode" => "openai/gpt-5",
        "pi" => "anthropic/claude-sonnet-5",
        _ => "model-slug",
    }
}

impl SettingsView {
    fn model_listing(&self, scope: &str) -> Listing {
        let provider = perihelion_engine::scope_provider(scope);
        let instance = self.settings.instances.get(scope);
        let custom = self.settings.custom_models_of(scope);
        let mut models: Vec<Model> = self
            .instance
            .catalog
            .iter()
            .filter(|(id, _)| !custom.contains(id))
            .map(|(id, name)| Model {
                id: id.clone(),
                name: name.clone(),
                custom: false,
            })
            .collect();
        models.extend(custom.iter().map(|id| {
            let name = self.settings.model_name_of(scope, id);
            Model {
                id: id.clone(),
                name: name.unwrap_or(id).to_owned(),
                custom: true,
            }
        }));
        if let Some(instance) = instance {
            models.sort_by_key(|m| {
                let at = instance.model_order.iter().position(|id| *id == m.id);
                at.unwrap_or(usize::MAX)
            });
        }
        let mut listing = Listing::default();
        for model in models {
            let key = crate::workspace::favorite_key(provider, &model.id);
            let hidden =
                !model.custom && instance.is_some_and(|i| i.hidden_models.contains(&model.id));
            if self.settings.favorite_models.contains(&key) {
                listing.favorites.push(model);
            } else if hidden {
                listing.hidden.push(model);
            } else {
                listing.shown.push(model);
            }
        }
        listing
    }

    fn change_models(
        &mut self,
        scope: &str,
        change: impl FnOnce(&mut InstanceSettings),
        cx: &mut Context<Self>,
    ) {
        match self.engine.set_instance(scope, change) {
            Ok(_) => {
                self.notice = None;
                self.adopt_instances(cx);
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't save the models: {error}").into());
            }
        }
        cx.notify();
    }

    fn toggle_favorite(&mut self, scope: &str, id: &str, cx: &mut Context<Self>) {
        let key = crate::workspace::favorite_key(perihelion_engine::scope_provider(scope), id);
        match self.engine.toggle_favorite_model(&key) {
            Ok(saved) => {
                let favorites = saved.favorite_models;
                self.adopt_saved(|s| s.favorite_models.clone_from(&favorites), cx);
                self.notice = None;
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't save the favorite: {error}").into());
            }
        }
        cx.notify();
    }

    /// Swaps `id` with its neighbour in its own group and keeps the order.
    fn move_model(&mut self, scope: &str, id: &str, up: bool, cx: &mut Context<Self>) {
        let listing = self.model_listing(scope);
        let mut order: Vec<String> = listing.all().map(|m| m.id.clone()).collect();
        let Some(at) = order.iter().position(|m| m == id) else {
            return;
        };
        let to = if up { at.saturating_sub(1) } else { at + 1 };
        if to >= order.len() {
            return;
        }
        order.swap(at, to);
        self.change_models(scope, |i| i.model_order = order, cx);
    }

    fn start_editing_model(
        &mut self,
        id: &str,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.instance.adding = false;
        self.instance.editing = Some(id.to_owned());
        let name = name.to_owned();
        self.instance
            .model_name
            .update(cx, |state, cx| state.set_value(name, window, cx));
        cx.notify();
    }

    /// Closes the add and edit fields and empties them.
    pub(super) fn close_model_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.instance.adding = false;
        self.instance.editing = None;
        for input in [&self.instance.model, &self.instance.model_name] {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        cx.notify();
    }

    pub(super) fn save_model_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(scope), Some(id)) = (
            self.instance.provider.clone(),
            self.instance.editing.clone(),
        ) else {
            return;
        };
        let name = read_text(&self.instance.model_name, cx);
        self.change_models(
            &scope,
            |i| {
                if name.is_empty() || name == id {
                    i.model_names.remove(&id);
                } else {
                    i.model_names.insert(id, name);
                }
            },
            cx,
        );
        if self.notice.is_none() {
            self.close_model_form(window, cx);
            self.refresh_agents();
            cx.emit(SettingsEvent::ProvidersChanged);
        }
    }

    /// Why the typed id can't be added, in T3 Code's words.
    pub(super) fn model_id_problem(&self, scope: &str, id: &str) -> Option<String> {
        if id.is_empty() {
            Some("Enter a model slug.".into())
        } else if self.instance.catalog.iter().any(|(known, _)| known == id)
            && !self
                .settings
                .custom_models_of(scope)
                .iter()
                .any(|m| m == id)
        {
            Some("That model is already built in.".into())
        } else if id.len() > MAX_ID {
            Some(format!("Model slugs must be {MAX_ID} characters or less."))
        } else {
            (self
                .settings
                .custom_models_of(scope)
                .iter()
                .any(|m| m == id))
            .then(|| "That custom model is already saved.".into())
        }
    }

    pub(super) fn render_models(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(scope) = self.instance.provider.clone() else {
            return div().into_any_element();
        };
        let listing = self.model_listing(&scope);
        let total = listing.all().count();
        let favorites = listing.favorites.len();
        let hidden = listing.hidden.len();
        let builtin: Vec<String> = listing
            .all()
            .filter(|m| !m.custom)
            .map(|m| m.id.clone())
            .collect();
        let query = read_text(&self.instance.filter, cx).to_lowercase();
        let filtering = !query.is_empty() && total > FILTER_FROM;
        let matches = |m: &&Model| {
            !filtering
                || m.id.to_lowercase().contains(&query)
                || m.name.to_lowercase().contains(&query)
        };
        let muted = look.muted;
        let label = |text: &str| {
            div()
                .pt_1()
                .text_xs()
                .font_medium()
                .text_color(muted)
                .child(text.to_owned())
                .into_any_element()
        };

        let mut rows = Vec::new();
        let groups = [
            (listing.favorites.as_slice(), "Favorites", false),
            (
                listing.shown.as_slice(),
                if favorites > 0 { "All" } else { "" },
                false,
            ),
            (listing.hidden.as_slice(), "Hidden from picker", true),
        ];
        for (group, title, is_hidden) in groups {
            let shown: Vec<&Model> = group.iter().filter(matches).collect();
            if shown.is_empty() {
                continue;
            }
            if !title.is_empty() {
                rows.push(label(title));
            }
            for (ix, model) in shown.iter().enumerate() {
                let edge = (ix == 0, ix + 1 == shown.len());
                rows.push(self.render_model_row(
                    &scope,
                    model,
                    title == "Favorites",
                    is_hidden,
                    (!filtering && !is_hidden).then_some(edge),
                    look,
                    cx,
                ));
            }
        }
        if rows.is_empty() {
            let empty = if total > 0 {
                "No models match."
            } else {
                "No models reported for this provider yet."
            };
            rows.push(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(empty)
                    .into_any_element(),
            );
        }

        let mut counts = format!("{total} models");
        if favorites > 0 {
            counts.push_str(&format!(" · {favorites} favorites"));
        }
        if hidden > 0 {
            counts.push_str(&format!(" · {hidden} hidden"));
        }
        let bulk = |id: &'static str, text: &'static str, to_hide: Vec<String>| {
            let scope = scope.clone();
            Button::new(id)
                .ghost()
                .small()
                .label(text)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let hide = to_hide.clone();
                    this.change_models(&scope, |i| i.hidden_models = hide, cx);
                }))
        };
        let head = h_flex()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(div().flex_1().text_xs().text_color(muted).child(counts))
            .when(!builtin.is_empty(), |head| {
                head.child(bulk("models-disable-all", "Disable all", builtin.clone()))
                    .child(bulk("models-enable-all", "Enable all", Vec::new()))
            });

        let field = |input, name: &'static str| {
            div().flex_1().min_w_0().child(
                Input::new(input)
                    .aria_label(name)
                    .px_3()
                    .h(theme::layout::input_h()),
            )
        };
        let adding = self.instance.adding || !read_text(&self.instance.model, cx).is_empty();
        let add = if adding {
            h_flex()
                .gap_2()
                .items_center()
                .flex_wrap()
                .child(field(&self.instance.model, "Model ID"))
                .child(field(&self.instance.model_name, "Display name"))
                .child(
                    Button::new("custom-model-add")
                        .outline()
                        .small()
                        .label("Add")
                        .disabled(
                            self.form_removed() || self.locked_by(&["custom_models"]).is_some(),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.save_custom_models(None, window, cx)
                        })),
                )
                .child(
                    Button::new("custom-model-cancel")
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.close_model_form(window, cx)),
                        ),
                )
        } else {
            h_flex().child(
                Button::new("custom-model-open")
                    .outline()
                    .small()
                    .icon(IconName::Plus)
                    .label("Add custom model")
                    .disabled(self.form_removed())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_model_form(window, cx);
                        this.instance.adding = true;
                        this.instance
                            .model
                            .update(cx, |state, cx| state.focus(window, cx));
                    })),
            )
        };

        v_flex()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Model preferences and custom models are saved for this instance."),
            )
            .when(total > FILTER_FROM, |section| {
                section.child(
                    Input::new(&self.instance.filter)
                        .aria_label("Filter models")
                        .px_3()
                        .h(theme::layout::input_h()),
                )
            })
            .child(head)
            .children(rows)
            .child(add)
            .children(self.removed_reason(look))
            .into_any_element()
    }

    /// `edge` says whether the row is first and last of those it can move among.
    #[allow(clippy::too_many_arguments)]
    fn render_model_row(
        &self,
        scope: &str,
        model: &Model,
        favorite: bool,
        hidden: bool,
        edge: Option<(bool, bool)>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = model.id.clone();
        let name = model.name.clone();
        let button = |kind: &str| SharedString::from(format!("model-{kind}-{id}"));
        if self.instance.editing.as_deref() == Some(id.as_str()) {
            return h_flex()
                .gap_2()
                .items_center()
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.instance.model_name)
                            .aria_label("Display name")
                            .px_3()
                            .h(theme::layout::input_h()),
                    ),
                )
                .child(
                    Button::new("model-edit-save")
                        .outline()
                        .small()
                        .label("Save")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.save_model_edit(window, cx)),
                        ),
                )
                .child(
                    Button::new("model-edit-cancel")
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.close_model_form(window, cx)),
                        ),
                )
                .into_any_element();
        }
        let star = {
            let (scope, id) = (scope.to_owned(), id.clone());
            let label = if favorite {
                format!("Remove {name} from favorites")
            } else {
                format!("Add {name} to favorites")
            };
            Button::new(button("favorite"))
                .ghost()
                .xsmall()
                .icon(IconName::Star)
                .text_color(if favorite {
                    cx.theme().warning
                } else {
                    look.muted
                })
                .accessibility_label(label)
                .disabled(self.locked_by(&["favorite_models"]).is_some())
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_favorite(&scope, &id, cx)))
        };
        let arrow = |up: bool, off: bool| {
            let (scope, id) = (scope.to_owned(), id.clone());
            let (icon, way) = if up {
                (IconName::ArrowUp, "up")
            } else {
                (IconName::ArrowDown, "down")
            };
            Button::new(button(way))
                .ghost()
                .xsmall()
                .icon(icon)
                .disabled(off || self.locked_by(&["instances"]).is_some())
                .accessibility_label(format!("Move {name} {way}"))
                .on_click(cx.listener(move |this, _, _, cx| this.move_model(&scope, &id, up, cx)))
        };
        let mut row = h_flex().gap_2().items_center().child(star).child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .items_center()
                .child(div().text_sm().truncate().child(name.clone()))
                .when(name != id, |names| {
                    names.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(look.mono.clone())
                            .text_color(look.muted)
                            .child(id.clone()),
                    )
                })
                .when(model.custom, |names| {
                    names.child(
                        div()
                            .flex_none()
                            .px_1p5()
                            .rounded_sm()
                            .bg(look.active)
                            .text_xs()
                            .text_color(look.muted)
                            .child("custom"),
                    )
                }),
        );
        if let Some((first, last)) = edge {
            row = row.child(arrow(true, first)).child(arrow(false, last));
        }
        if model.custom {
            let edit = {
                let (id, name) = (id.clone(), name.clone());
                Button::new(button("edit"))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Pencil)
                    .accessibility_label("Edit name and options")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_editing_model(&id, &name, window, cx)
                    }))
            };
            let remove = {
                let id = id.clone();
                Button::new(button("remove"))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Trash)
                    .accessibility_label("Remove custom model")
                    .disabled(self.form_removed() || self.locked_by(&["custom_models"]).is_some())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.save_custom_models(Some(&id), window, cx)
                    }))
            };
            row = row.child(edit).child(remove);
        }
        let tip = if model.custom {
            "Custom models are always shown in the picker"
        } else if hidden {
            "Hidden from picker"
        } else {
            "Shown in picker"
        };
        let (scope, toggled) = (scope.to_owned(), id.clone());
        row.child(
            Switch::new(button("shown"))
                .accessibility_label(format!("Show {name} in the model picker"))
                .tooltip(tip)
                .checked(!hidden)
                .disabled(model.custom || self.locked_by(&["instances"]).is_some())
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    let (on, id) = (*on, toggled.clone());
                    this.change_models(
                        &scope,
                        |i| {
                            i.hidden_models.retain(|m| *m != id);
                            if !on {
                                i.hidden_models.push(id);
                            }
                        },
                        cx,
                    );
                })),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_view::SettingsTab;
    use gpui_kit::{AppContext as _, base::Root, px, size, test::TestWindowExt as _};
    use perihelion_engine::Engine;

    #[gpui_kit::test]
    fn a_model_is_hidden_moved_and_named(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine
            .set_custom_models("codex", vec!["own".into()])
            .unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(1200.), px(1600.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                this.tab = SettingsTab::Providers;
                this.refresh_agents();
                this.show_provider("codex", cx);
                this.sync_provider_page(window, cx);
                this.instance.catalog = vec![
                    ("a".into(), "Model A".into()),
                    ("b".into(), "Model B".into()),
                ];
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        let window: gpui_kit::AnyWindowHandle = frame.into();
        // Models sit below the fold of the detail pane.
        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| {
                this.open_group(crate::settings_view::Group::Models, window, cx)
            });
        })
        .unwrap();
        for _ in 0..3 {
            cx.update_window(window, |_, window, app| window.render_frame(app))
                .unwrap();
            cx.run_until_parked();
        }
        let click = |id: &'static str, cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.click(id, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let own = |engine: &Engine| {
            let settings = engine.settings().unwrap();
            settings.instances.get("codex").cloned().unwrap_or_default()
        };
        click("model-shown-a", cx);
        assert_eq!(own(&engine).hidden_models, ["a"]);
        click("models-enable-all", cx);
        assert!(own(&engine).hidden_models.is_empty());
        click("model-down-a", cx);
        assert_eq!(own(&engine).model_order, ["b", "a", "own"]);
        click("models-disable-all", cx);
        // A model the user added is always shown.
        assert_eq!(own(&engine).hidden_models, ["b", "a"]);

        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| {
                this.start_editing_model("own", "own", window, cx);
                this.instance
                    .model_name
                    .update(cx, |s, cx| s.set_value("My model", window, cx));
                this.save_model_edit(window, cx);
                assert!(this.notice.is_none());
                assert_eq!(
                    this.model_id_problem("codex", "a").as_deref(),
                    Some("That model is already built in.")
                );
            });
        })
        .unwrap();
        let codex = engine.workspace_agents();
        let codex = codex.iter().find(|a| a.id == "codex").unwrap();
        assert!(codex.models.iter().any(|m| m.label == "My model"));
        // Removing the model forgets its name.
        cx.update_window(window, |_, window, app| {
            view.update(app, |this, cx| {
                this.save_custom_models(Some("own"), window, cx)
            });
        })
        .unwrap();
        assert!(own(&engine).model_names.is_empty());
    }
}
