//! The models that are counted and left out, T3 Code's `usageModelFilter`: it
//! applies to a model's own name, before "Map to".

use gpui_kit::WeakEntity;
use perihelion_engine::{ModelFilter, ModelSelector, UsageProvider};

use super::*;

/// The two lists and the row that adds to them.
pub(super) fn lists(
    owner: &WeakEntity<Workspace>,
    filter: &ModelFilter,
    provider: Option<UsageProvider>,
    model: &Entity<InputState>,
    cx: &App,
) -> impl IntoElement + use<> {
    let muted = cx.theme().muted_foreground;
    let list = |include: bool, title: &'static str, note: &'static str| {
        let models: &[ModelSelector] = match include {
            true => filter.include.as_deref().unwrap_or_default(),
            false => &filter.exclude,
        };
        v_flex()
            .gap_1()
            .child(div().font_semibold().child(title))
            .when(models.is_empty(), |list| {
                list.child(div().text_color(muted).child(note))
            })
            .children(models.iter().enumerate().map(|(ix, selector)| {
                let agent = selector
                    .provider
                    .as_deref()
                    .map(|id| UsageProvider::from_id(id).map_or(id, |p| p.label()));
                let text = match agent {
                    Some(agent) => format!("{} · {agent}", selector.model),
                    None => format!("{} · any agent", selector.model),
                };
                let kind = if include { "count" } else { "leave" };
                let (owner, selector) = (owner.clone(), selector.clone());
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().child(text))
                    .child(
                        Button::new(SharedString::from(format!("usage-model-{kind}-{ix}")))
                            .ghost()
                            .xsmall()
                            .label("Remove")
                            .accessibility_label(format!("Remove {}", selector.model))
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.change_usage_settings(
                                        |s| s.model_filter.remove(include, &selector),
                                        cx,
                                    )
                                });
                            }),
                    )
            }))
    };
    let agents = [None]
        .into_iter()
        .chain(
            UsageProvider::ALL
                .into_iter()
                .filter(|p| p.has_history())
                .map(Some),
        )
        .map(|choice| {
            let label = choice.map_or("Any agent", |p| p.label());
            let owner = owner.clone();
            Button::new(SharedString::from(format!(
                "usage-model-agent-{}",
                choice.map_or("any", |p| p.id())
            )))
            .xsmall()
            .label(label)
            .accessibility_label(format!("Model of {label}"))
            .when(choice == provider, |b| b.primary())
            .when(choice != provider, |b| b.outline())
            .on_click(move |_, window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.usage_overview.page.filter_provider = choice;
                    cx.notify();
                });
                window.refresh();
            })
        });
    let add = |include: bool, id: &'static str, label: &'static str| {
        let (owner, model) = (owner.clone(), model.clone());
        Button::new(id)
            .outline()
            .small()
            .label(label)
            .on_click(move |_, window, cx| {
                let name = model.read(cx).value().to_string();
                if name.trim().is_empty() {
                    return;
                }
                let saved = owner.update(cx, |this, cx| {
                    let provider = this.usage_overview.page.filter_provider;
                    this.change_usage_settings(|s| s.model_filter.add(include, provider, &name), cx)
                });
                if saved.unwrap_or(false) {
                    model.update(cx, |state, cx| state.set_value("", window, cx));
                }
            })
    };
    v_flex()
        .id("usage-model-filter")
        .gap_2()
        .pt_2()
        .border_t_1()
        .border_color(cx.theme().border)
        .child(list(
            true,
            "Count only",
            "Every model is counted. Add one to count only the listed models.",
        ))
        .child(list(false, "Leave out", "No model is left out."))
        .child(Input::new(model).small())
        .child(h_flex().gap_1().flex_wrap().children(agents))
        .child(
            h_flex()
                .gap_2()
                .child(add(true, "usage-model-count", "Count only"))
                .child(add(false, "usage-model-leave", "Leave out")),
        )
}
