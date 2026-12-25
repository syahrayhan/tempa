//! Custom model prices, "Map to" and hidden models, T3 Code's
//! `UsagePriceOverrides.tsx` in one dialog.

use gpui_kit::component::WindowExt as _;
use perihelion_engine::ModelPrice;

use super::*;

#[derive(Debug, PartialEq)]
enum Entry {
    MapTo(String),
    Price(ModelPrice),
}

/// The form's values: a "Map to" target, or a price per million tokens.
fn entry(model: &str, map_to: &str, prices: [&str; 4]) -> Result<(String, Entry), &'static str> {
    let (model, map_to) = (model.trim(), map_to.trim());
    if model.is_empty() {
        return Err("Enter a model ID.");
    }
    let amount = |text: &str| match text.trim() {
        "" => Ok(None),
        text => text
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 0.)
            .map(Some)
            .ok_or("A price is a number of dollars, 0 or more."),
    };
    let [input, output, cache_read, cache_write] = prices;
    let (input, output) = (amount(input)?, amount(output)?);
    let (cache_read, cache_write) = (amount(cache_read)?, amount(cache_write)?);
    if !map_to.is_empty() {
        if map_to == model {
            return Err("A model cannot map to itself.");
        }
        if [input, output, cache_read, cache_write]
            .iter()
            .any(Option::is_some)
        {
            return Err("Use either Map to or prices, not both.");
        }
        return Ok((model.into(), Entry::MapTo(map_to.into())));
    }
    let (Some(input), Some(output)) = (input, output) else {
        return Err("Enter the input and output price.");
    };
    let price = ModelPrice {
        input,
        output,
        cache_read,
        cache_write,
    };
    Ok((model.into(), Entry::Price(price)))
}

#[derive(Clone)]
struct Form {
    model: Entity<InputState>,
    map_to: Entity<InputState>,
    prices: [(&'static str, Entity<InputState>); 4],
}

impl Workspace {
    /// Opens the price editor, filled in for `model`.
    pub(super) fn open_usage_prices(
        &mut self,
        model: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.usage_overview.page.price_error = None;
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let form = Form {
            model: input("Model ID"),
            map_to: input("Model ID to count it as"),
            prices: ["Input", "Output", "Cache read", "Cache write"]
                .map(|label| (label, input("USD per million"))),
        };
        if let Some(model) = model {
            form.model
                .update(cx, |state, cx| state.set_value(model, window, cx));
        }
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(workspace) = owner.upgrade() else {
                return dialog.title("Model prices");
            };
            let page = &workspace.read(cx).usage_overview.page;
            let (settings, error) = (page.settings.clone(), page.price_error);
            let max = window.viewport_size();
            let row = |id: String, text: String, label: &'static str| {
                (
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().min_w_0().truncate().child(text)),
                    Button::new(SharedString::from(id))
                        .ghost()
                        .xsmall()
                        .label(label),
                )
            };
            let mut list = v_flex().gap_1();
            let per_million = |price: f64| format!("${price}");
            let priced = settings.prices.iter().map(|(model, price)| {
                let text = format!(
                    "{model} · in {} · out {}",
                    per_million(price.input),
                    per_million(price.output)
                );
                (model.clone(), text)
            });
            let mapped = settings
                .aliases
                .iter()
                .map(|(model, target)| (model.clone(), format!("{model} · mapped to {target}")));
            for (ix, (model, text)) in priced.chain(mapped).enumerate() {
                let (line, button) = row(format!("usage-price-remove-{ix}"), text, "Remove");
                let owner = owner.clone();
                list = list.child(
                    line.child(
                        button
                            .accessibility_label(format!("Remove {model}"))
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.change_usage_settings(
                                        |s| {
                                            s.prices.remove(&model);
                                            s.aliases.remove(&model);
                                        },
                                        cx,
                                    )
                                });
                            }),
                    ),
                );
            }
            for (ix, selector) in settings.model_filter.exclude.iter().enumerate() {
                let text = format!("{} · hidden", selector.model);
                let (line, button) = row(format!("usage-model-show-{ix}"), text, "Show");
                let (owner, selector) = (owner.clone(), selector.clone());
                list = list.child(
                    line.child(
                        button
                            .accessibility_label(format!("Show {}", selector.model))
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.change_usage_settings(
                                        |s| s.model_filter.exclude.retain(|held| held != &selector),
                                        cx,
                                    )
                                });
                            }),
                    ),
                );
            }
            let field = |label: &'static str, state: &Entity<InputState>| {
                h_flex()
                    .gap_2()
                    .child(div().w(px(96.)).flex_none().child(label))
                    .child(div().flex_1().child(Input::new(state).small()))
            };
            let save = {
                let (owner, form) = (owner.clone(), form.clone());
                move |_: &_, window: &mut Window, cx: &mut App| {
                    let text = |state: &Entity<InputState>| state.read(cx).value().to_string();
                    let prices = form.prices.each_ref().map(|(_, state)| text(state));
                    let entry = entry(
                        &text(&form.model),
                        &text(&form.map_to),
                        prices.each_ref().map(String::as_str),
                    );
                    let saved = owner.update(cx, |this, cx| match entry {
                        Ok((model, entry)) => {
                            let saved = this.change_usage_settings(
                                |s| {
                                    s.prices.remove(&model);
                                    s.aliases.remove(&model);
                                    match entry {
                                        Entry::MapTo(target) => {
                                            s.aliases.insert(model, target);
                                        }
                                        Entry::Price(price) => {
                                            s.prices.insert(model, price);
                                        }
                                    }
                                },
                                cx,
                            );
                            this.usage_overview.page.price_error =
                                (!saved).then_some("Couldn't save the price. Try again.");
                            saved
                        }
                        Err(error) => {
                            this.usage_overview.page.price_error = Some(error);
                            cx.notify();
                            false
                        }
                    });
                    if saved.unwrap_or(false) {
                        window.close_dialog(cx);
                    } else {
                        window.refresh();
                    }
                }
            };
            dialog
                .title("Model prices")
                .w((max.width - px(40.)).clamp(px(260.), px(520.)))
                .child(
                    v_flex()
                        .id("usage-prices-body")
                        .max_h((max.height - px(200.)).max(px(120.)))
                        .overflow_y_scroll()
                        .gap_2()
                        .text_sm()
                        .child(div().text_color(cx.theme().muted_foreground).child(
                            "US dollars per million tokens. A price replaces the built-in rate; \
                             Map to counts a model as another one.",
                        ))
                        .child(list)
                        .child(field("Model ID", &form.model))
                        .child(field("Map to", &form.map_to))
                        .children(form.prices.iter().map(|(label, state)| field(label, state)))
                        .children(
                            error.map(|error| div().text_color(cx.theme().danger).child(error)),
                        ),
                )
                .footer(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("usage-price-close")
                                .ghost()
                                .small()
                                .label("Close")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("usage-price-save")
                                .primary()
                                .small()
                                .label("Save")
                                .on_click(save),
                        ),
                )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_takes_a_target_or_a_price_never_both_or_junk() {
        let price = ModelPrice {
            input: 1.5,
            output: 0.,
            cache_read: None,
            cache_write: Some(2.),
        };
        assert_eq!(
            entry(" m ", "", ["1.5", "0", "", "2"]),
            Ok(("m".into(), Entry::Price(price)))
        );
        assert_eq!(
            entry("m", "n", [""; 4]),
            Ok(("m".into(), Entry::MapTo("n".into())))
        );
        for (model, map_to, prices) in [
            ("", "", ["1", "1", "", ""]),
            ("m", "", ["1", "", "", ""]),
            ("m", "", ["-1", "1", "", ""]),
            ("m", "", ["NaN", "1", "", ""]),
            ("m", "m", [""; 4]),
            ("m", "n", ["1", "", "", ""]),
        ] {
            assert!(entry(model, map_to, prices).is_err(), "{model} {map_to}");
        }
    }
}
