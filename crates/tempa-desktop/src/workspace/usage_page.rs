//! The Usage page, laid out like T3 Code's `UsagePage.tsx`: cost, tokens and
//! limits, read from the agents' own histories once the user allowed it.

use std::sync::Arc;

use gpui_kit::component::{switch::Switch, tooltip::Tooltip};
use gpui_kit::{Background, Div, FocusHandle, Stateful, pattern_slash, relative};
use tempa_engine::{
    Savings, SourceState, UsageData, UsageProvider, UsageRange, UsageReport, UsageSettings,
    format_percent, format_tokens, format_usd,
};

use super::*;

gpui_kit::actions!(
    usage,
    [
        ShowCost,
        ShowTokens,
        ShowLimits,
        PastDay,
        PastWeek,
        PastMonth,
        PastQuarter,
        CloseUsage
    ]
);

const CONTEXT: &str = "TempaUsage";
const CHART_HEIGHT: f32 = 160.;
/// Models with their own colour in the chart; the rest share one.
const CHART_MODELS: usize = 5;

/// The page's own keys, which apply only while it has the focus.
pub(super) fn init(cx: &mut App) {
    macro_rules! keys {
        ($($chord:literal => $action:ident),* $(,)?) => {
            [$(KeyBinding::new($chord, $action, Some(CONTEXT))),*]
        };
    }
    cx.bind_keys(keys!(
        "c" => ShowCost,
        "t" => ShowTokens,
        "l" => ShowLimits,
        "escape" => CloseUsage,
    ));
    // macOS reports a shifted digit as its symbol, and keeps Cmd+Shift+3 and 4
    // for screenshots, so T3 uses Cmd+Option for those there.
    #[cfg(target_os = "macos")]
    cx.bind_keys(keys!(
        "cmd-shift-1" => PastDay, "cmd-!" => PastDay, "cmd-alt-1" => PastDay,
        "cmd-shift-2" => PastWeek, "cmd-@" => PastWeek, "cmd-alt-2" => PastWeek,
        "cmd-shift-3" => PastMonth, "cmd-#" => PastMonth, "cmd-alt-3" => PastMonth,
        "cmd-shift-4" => PastQuarter, "cmd-$" => PastQuarter, "cmd-alt-4" => PastQuarter,
    ));
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys(keys!(
        "ctrl-shift-1" => PastDay, "ctrl-!" => PastDay,
        "ctrl-shift-2" => PastWeek, "ctrl-@" => PastWeek,
        "ctrl-shift-3" => PastMonth, "ctrl-#" => PastMonth,
        "ctrl-shift-4" => PastQuarter, "ctrl-$" => PastQuarter,
    ));
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Metric {
    #[default]
    Cost,
    Tokens,
    Limits,
}

#[derive(Default)]
pub(super) struct Page {
    pub(super) metric: Metric,
    range: UsageRange,
    /// The breakdown table shows days or hours instead of models.
    by_time: bool,
    pub(super) data: Option<Result<Arc<UsageData>, String>>,
    pub(super) settings: UsageSettings,
    loading: bool,
    generation: u64,
    focus: Option<FocusHandle>,
    previous: Option<Panel>,
    pub(super) price_error: Option<&'static str>,
    /// Why the settings, and so the access answers, could not be read.
    unreadable: Option<String>,
    /// Agents switched off in the access question.
    declined: HashSet<UsageProvider>,
}

impl Page {
    /// Drops the totals, and the answer of a scan still running.
    pub(super) fn forget(&mut self) {
        self.generation += 1;
        self.loading = false;
        self.data = None;
    }
}

/// How much of the agent's colour each further model of it keeps.
const SHADES: [f32; CHART_MODELS] = [1., 0.68, 0.48, 0.34, 0.24];

/// One colour per model row: its agent's, fainter for each further model. Rows
/// past [`CHART_MODELS`] share the hatching of "Other".
fn model_colors(report: &UsageReport, cx: &App) -> Vec<Background> {
    let background = cx.theme().background;
    (0..report.models.len())
        .map(|rank| {
            let provider = report.models[rank].provider;
            let nth = report.models[..rank]
                .iter()
                .filter(|m| m.provider == provider)
                .count();
            match SHADES.get(nth) {
                Some(shade) if rank < CHART_MODELS => background
                    .blend(theme::usage_color(provider, cx).opacity(*shade))
                    .into(),
                _ => other_fill(cx),
            }
        })
        .collect()
}

/// Hatched, so it cannot pass for one of Codex's greys.
fn other_fill(cx: &App) -> Background {
    pattern_slash(cx.theme().muted_foreground, 1.5, 3.)
}

fn card(cx: &App) -> Div {
    v_flex()
        .p_3()
        .gap_2()
        .border_1()
        .rounded_md()
        .border_color(cx.theme().border)
}

fn muted(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn savings_text(savings: Savings) -> String {
    match savings {
        Savings::Complete(saved) => format_usd(saved),
        Savings::Partial(saved) => format!("{} (partial)", format_usd(saved)),
        Savings::Unavailable => "Unavailable".into(),
    }
}

/// One labelled share of a total, with its bar.
fn share_row(label: &str, value: String, share: f64, cx: &App) -> Div {
    let share = share.clamp(0., 1.);
    v_flex()
        .gap_1()
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                .child(div().flex_1().child(label.to_owned()))
                .child(value)
                .child(
                    div()
                        .w(px(48.))
                        .text_right()
                        .text_color(cx.theme().muted_foreground)
                        .child(format_percent(share)),
                ),
        )
        .child(
            div().h(px(3.)).w_full().bg(cx.theme().muted).child(
                div()
                    .h_full()
                    .w(relative(share as f32))
                    .bg(cx.theme().chart_1),
            ),
        )
}

fn choice(
    id: &'static str,
    label: &'static str,
    selected: bool,
    cx: &mut Context<Workspace>,
    pick: impl Fn(&mut Workspace, &mut Context<Workspace>) + 'static,
) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .label(label)
        .selected(selected)
        .toggled(selected)
        .accessibility_label(label)
        .on_click(cx.listener(move |this, _, _, cx| pick(this, cx)))
}

impl Workspace {
    pub(super) fn toggle_usage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Usage {
            self.close_usage(window, cx);
        } else {
            self.open_usage(window, cx);
        }
    }

    pub(super) fn open_usage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel != Panel::Usage {
            self.usage_overview.page.previous = Some(self.panel);
            self.panel = Panel::Usage;
        }
        let focus = self
            .usage_overview
            .page
            .focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        window.focus(&focus, cx);
        self.load_usage(cx);
    }

    fn close_usage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel = match self.usage_overview.page.previous.take() {
            // Its view may be gone, so it is opened rather than shown.
            Some(Panel::Settings) => return self.open_settings(window, cx),
            None => Panel::Chat,
            Some(panel) => panel,
        };
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    /// Rescans in the background and keeps showing the last totals meanwhile.
    pub(super) fn load_usage(&mut self, cx: &mut Context<Self>) {
        self.usage_overview.page.unreadable = self.sync_usage_access(cx).err();
        let page = &mut self.usage_overview.page;
        page.generation += 1;
        page.loading = true;
        let generation = page.generation;
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let data = cx
                .background_spawn(async move { engine.usage_data() })
                .await;
            let _ = this.update(cx, |this, cx| {
                let page = &mut this.usage_overview.page;
                if page.generation == generation {
                    page.loading = false;
                    page.data = Some(data.map(Arc::new).map_err(|e| e.to_string()));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Takes the stored access answers live, dropping from the screen what was
    /// read from an agent that is no longer allowed.
    pub(super) fn sync_usage_access(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let current = self.engine.settings().map_err(|e| e.to_string())?;
        let usage = current.usage;
        // An instance switched off for usage since the last look.
        let denied = current.instances.iter().any(|(scope, instance)| {
            instance.usage_off
                && !self
                    .settings
                    .instances
                    .get(scope)
                    .is_some_and(|before| before.usage_off)
        });
        self.settings.instances = current.instances;
        let overview = &mut self.usage_overview;
        let revoked = UsageProvider::ALL.into_iter().any(|p| {
            !usage.allowed(p)
                && (overview.page.settings.allowed(p) || self.settings.usage.allowed(p))
        });
        overview.page.settings = usage.clone();
        self.settings.usage = usage;
        if revoked || denied {
            // Also discards a scan still running.
            overview.page.forget();
            self.forget_refused_limits();
        }
        cx.notify();
        Ok(())
    }

    /// Returns whether it was saved.
    pub(super) fn change_usage_settings(
        &mut self,
        change: impl FnOnce(&mut UsageSettings),
        cx: &mut Context<Self>,
    ) -> bool {
        match self.engine.update_usage_settings(change) {
            Ok(()) => {
                self.load_usage(cx);
                true
            }
            Err(error) => {
                self.fail("Couldn't save usage settings", error);
                false
            }
        }
    }

    fn answer_usage_access(&mut self, allow: bool, window: &mut Window, cx: &mut Context<Self>) {
        // The question's button had the focus and is about to go.
        if let Some(focus) = &self.usage_overview.page.focus {
            window.focus(focus, cx);
        }
        let declined = std::mem::take(&mut self.usage_overview.page.declined);
        let unasked = self.usage_overview.page.settings.unasked();
        self.change_usage_settings(
            |settings| {
                for provider in unasked {
                    settings
                        .access
                        .insert(provider.id().into(), allow && !declined.contains(&provider));
                }
            },
            cx,
        );
    }

    pub(super) fn render_usage(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let page = &self.usage_overview.page;
        let metric = page.metric;
        let report = match &page.data {
            Some(Ok(data)) => UsageRange::ALL
                .iter()
                .position(|range| *range == page.range)
                .map(|ix| (data.clone(), ix)),
            _ => None,
        };
        let error = match &page.data {
            Some(Err(error)) => Some(error.clone()),
            _ => None,
        };
        let question = !page.settings.unasked().is_empty();
        let body = if let Some(error) = &page.unreadable {
            muted(format!("Usage settings could not be read: {error}"), cx).into_any_element()
        } else if question {
            self.render_usage_question(cx)
        } else if metric == Metric::Limits {
            self.render_usage_limits(cx)
        } else if let Some(error) = error {
            muted(format!("Usage could not be read: {error}"), cx).into_any_element()
        } else if let Some((data, ix)) = report
            && let Some(report) = data.reports.get(ix)
        {
            self.render_usage_report(report, &data, cx)
        } else {
            h_flex()
                .gap_2()
                .child(Spinner::new())
                .child(muted("Reading local history…", cx))
                .into_any_element()
        };
        let header = self.render_usage_header(cx);
        v_flex()
            .id("usage-page")
            .key_context(CONTEXT)
            .when_some(self.usage_overview.page.focus.as_ref(), |view, focus| {
                view.track_focus(focus)
            })
            .size_full()
            .overflow_y_scroll()
            .on_action(cx.listener(|this, _: &ShowCost, _, cx| this.show_metric(Metric::Cost, cx)))
            .on_action(
                cx.listener(|this, _: &ShowTokens, _, cx| this.show_metric(Metric::Tokens, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ShowLimits, _, cx| this.show_metric(Metric::Limits, cx)),
            )
            .on_action(cx.listener(|this, _: &PastDay, _, cx| this.show_range(UsageRange::Day, cx)))
            .on_action(
                cx.listener(|this, _: &PastWeek, _, cx| this.show_range(UsageRange::Week, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PastMonth, _, cx| this.show_range(UsageRange::Month, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PastQuarter, _, cx| {
                    this.show_range(UsageRange::Quarter, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &CloseUsage, window, cx| this.close_usage(window, cx)))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(1040.))
                    .mx_auto()
                    .p_4()
                    .gap_4()
                    .text_sm()
                    .child(header)
                    .child(body),
            )
            .into_any_element()
    }

    fn show_metric(&mut self, metric: Metric, cx: &mut Context<Self>) {
        self.usage_overview.page.metric = metric;
        cx.notify();
    }

    fn show_range(&mut self, range: UsageRange, cx: &mut Context<Self>) {
        self.usage_overview.page.range = range;
        cx.notify();
    }

    fn render_usage_header(&self, cx: &mut Context<Self>) -> Div {
        let page = &self.usage_overview.page;
        let (metric, range, loading) = (page.metric, page.range, page.loading);
        let window = match &page.data {
            Some(Ok(data)) if metric != Metric::Limits => UsageRange::ALL
                .iter()
                .position(|r| *r == range)
                .and_then(|ix| data.reports.get(ix))
                .map(|report| report.window.clone()),
            _ => None,
        };
        let mut ranges = h_flex().gap_1();
        if metric != Metric::Limits {
            for (id, value) in [
                ("usage-range-day", UsageRange::Day),
                ("usage-range-week", UsageRange::Week),
                ("usage-range-month", UsageRange::Month),
                ("usage-range-quarter", UsageRange::Quarter),
            ] {
                ranges = ranges.child(choice(
                    id,
                    value.label(),
                    range == value,
                    cx,
                    move |this, cx| this.show_range(value, cx),
                ));
            }
        }
        let mut metrics = h_flex().gap_1();
        for (id, label, value) in [
            ("usage-cost", "Cost", Metric::Cost),
            ("usage-tokens", "Tokens", Metric::Tokens),
            ("usage-limits", "Limits", Metric::Limits),
        ] {
            metrics = metrics.child(choice(id, label, metric == value, cx, move |this, cx| {
                this.show_metric(value, cx)
            }));
        }
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(div().flex_1().font_semibold().text_lg().child("Usage"))
                    .child(ranges)
                    .child(metrics)
                    .child(
                        Button::new("usage-prices")
                            .outline()
                            .small()
                            .label("Model prices")
                            .accessibility_label("Model prices")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_usage_prices(None, window, cx)
                            })),
                    )
                    .when(metric != Metric::Limits, |row| {
                        row.child(
                            Button::new("refresh-usage")
                                .outline()
                                .small()
                                .icon(IconName::RefreshCw)
                                .disabled(loading)
                                .accessibility_label("Refresh")
                                .tooltip("Refresh")
                                .on_click(cx.listener(|this, _, _, cx| this.load_usage(cx))),
                        )
                    }),
            )
            .children(window.map(|window| muted(window, cx)))
    }

    /// Nothing is read for an agent before this is answered.
    fn render_usage_question(&self, cx: &mut Context<Self>) -> AnyElement {
        let page = &self.usage_overview.page;
        let unasked = page.settings.unasked();
        let none = unasked.iter().all(|p| page.declined.contains(p));
        let rows: Vec<_> = unasked
            .into_iter()
            .map(|provider| {
                let on = !page.declined.contains(&provider);
                h_flex()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .child(provider.label())
                            .child(muted(provider.reads(), cx)),
                    )
                    .child(
                        Switch::new(SharedString::from(format!("usage-ask-{}", provider.id())))
                            .accessibility_label(provider.label())
                            .checked(on)
                            .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                let declined = &mut this.usage_overview.page.declined;
                                if *on {
                                    declined.remove(&provider);
                                } else {
                                    declined.insert(provider);
                                }
                                cx.notify();
                            })),
                    )
            })
            .collect();
        card(cx)
            .gap_3()
            .child(div().font_semibold().child("Show agent usage?"))
            .child(muted(
                "Tempa reads these from each agent, system-wide. Pick which agents to allow. \
                 Change this later in Settings → Providers.",
                cx,
            ))
            .children(rows)
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("usage-deny")
                            .ghost()
                            .small()
                            .label("Don't allow")
                            .accessibility_label("Don't allow")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.answer_usage_access(false, window, cx)
                            })),
                    )
                    .child(
                        Button::new("usage-allow")
                            .primary()
                            .small()
                            .label("Allow")
                            .accessibility_label("Allow")
                            .disabled(none)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.answer_usage_access(true, window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_usage_report(
        &self,
        report: &UsageReport,
        data: &UsageData,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = self.usage_overview.page.metric == Metric::Tokens;
        let hourly = self.usage_overview.page.range == UsageRange::Day;
        let totals = &report.totals;
        let total_tokens = totals.tokens.total();

        let mut summary = card(cx)
            .flex_1()
            .min_w(px(260.))
            .child(div().text_2xl().font_semibold().child(if tokens {
                format_tokens(total_tokens)
            } else {
                format_usd(totals.cost)
            }))
            .child(muted(
                format!("{} · API estimate", sessions(totals.sessions)),
                cx,
            ));
        if totals.unpriced_records > 0 {
            summary = summary.child(muted(
                format!(
                    "API estimate excludes {} unpriced records.",
                    format_percent(totals.unpriced_share())
                ),
                cx,
            ));
        }
        for provider in &report.providers {
            let (value, detail) = if tokens {
                (
                    format_tokens(provider.tokens),
                    format!(
                        "{} of tokens · {}",
                        format_percent(ratio(provider.tokens as f64, total_tokens as f64)),
                        format_usd(provider.cost)
                    ),
                )
            } else {
                (
                    format_usd(provider.cost),
                    format!(
                        "{} of cost · {} tokens",
                        format_percent(ratio(provider.cost, totals.cost)),
                        format_tokens(provider.tokens)
                    ),
                )
            };
            summary = summary.child(
                v_flex()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .size_2()
                                    .rounded_full()
                                    .bg(theme::usage_color(provider.provider, cx)),
                            )
                            .child(div().flex_1().child(provider.provider.label()))
                            .child(value),
                    )
                    .child(muted(
                        format!("{} · {detail}", sessions(provider.sessions)),
                        cx,
                    )),
            );
        }

        let title = match (hourly, tokens) {
            (false, false) => "Daily cost",
            (false, true) => "Daily processed tokens",
            (true, false) => "Hourly cost",
            (true, true) => "Hourly processed tokens",
        };
        let chart = card(cx)
            .flex_1()
            .min_w(px(360.))
            .child(div().font_semibold().child(title))
            .child(usage_chart(report, tokens, cx));

        let stat = |label: &str, value: String, cx: &App| {
            v_flex()
                .min_w(px(130.))
                .child(muted(label.to_owned(), cx))
                .child(div().font_semibold().child(value))
        };
        let numbers = card(cx).child(div().font_semibold().child("Totals")).child(
            h_flex()
                .flex_wrap()
                .gap_4()
                .child(stat("Processed tokens", format_tokens(total_tokens), cx))
                .child(stat(
                    "Cached input",
                    format_tokens(totals.tokens.cached),
                    cx,
                ))
                .child(stat(
                    "Uncached input",
                    format_tokens(totals.tokens.input),
                    cx,
                ))
                .child(stat("Output", format_tokens(totals.tokens.output), cx))
                .child(stat(
                    "Cache-hit rate",
                    totals
                        .cache_hit_rate()
                        .map_or_else(|| "Unavailable".into(), format_percent),
                    cx,
                ))
                .child(stat("Cache savings", savings_text(totals.savings), cx)),
        );

        let mut shares = card(cx)
            .flex_1()
            .min_w(px(260.))
            .child(div().font_semibold().child(if tokens {
                "Tokens by type"
            } else {
                "Cost by type"
            }));
        if tokens {
            let t = totals.tokens;
            for (label, value) in [
                ("Input", t.input),
                ("Cache read", t.cached),
                ("Cache write", t.cache_write),
                ("Thinking", t.reasoning),
                ("Output", t.output.saturating_sub(t.reasoning)),
            ] {
                shares = shares.child(share_row(
                    label,
                    format_tokens(value),
                    ratio(value as f64, total_tokens as f64),
                    cx,
                ));
            }
        } else {
            let split = totals.by_type;
            for (label, value) in [
                ("Input", split.input),
                ("Cache read", split.cache_read),
                ("Cache write", split.cache_write),
                ("Output", split.output),
                ("Other", totals.unsplit),
            ] {
                shares = shares.child(share_row(
                    label,
                    format_usd(value),
                    ratio(value, totals.cost),
                    cx,
                ));
            }
        }
        let mut speeds = card(cx)
            .flex_1()
            .min_w(px(260.))
            .child(div().font_semibold().child("Cost by speed"));
        for (label, value) in ["Standard", "Fast", "Ultrafast"]
            .into_iter()
            .zip(totals.speed_cost)
        {
            speeds = speeds.child(share_row(
                label,
                format_usd(value),
                ratio(value, totals.cost),
                cx,
            ));
        }
        if totals.speed_premium > 0. {
            speeds = speeds.child(muted(
                format!("Premium {}", format_usd(totals.speed_premium)),
                cx,
            ));
        }

        let malformed: usize = data.sources.iter().map(|s| s.malformed).sum();
        let mut partial: Vec<&str> = data
            .sources
            .iter()
            .filter(|s| s.state == SourceState::Partial)
            .map(|s| s.provider.label())
            .collect();
        partial.dedup();
        let mut warnings: Vec<String> = partial
            .into_iter()
            .map(|label| format!("Some {label} history could not be read."))
            .collect();
        warnings.extend(
            data.sources
                .iter()
                .filter(|s| s.state == SourceState::Hidden)
                .map(|s| {
                    format!(
                        "{} history on the terminal login is not counted: a sensitive variable \
                         sets its folder.",
                        s.provider.label()
                    )
                }),
        );
        if malformed > 0 {
            warnings.push(format!(
                "{malformed} malformed or inconsistent usage record(s) were skipped; usage may be \
                 incomplete."
            ));
        }

        v_flex()
            .gap_4()
            .children(
                warnings
                    .into_iter()
                    .map(|text| div().text_color(theme::palette(cx).warning).child(text)),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_start()
                    .gap_4()
                    .child(summary)
                    .child(chart),
            )
            .child(numbers)
            .child(
                h_flex()
                    .flex_wrap()
                    .items_start()
                    .gap_4()
                    .child(shares)
                    .child(speeds),
            )
            .child(self.render_usage_breakdown(report, cx))
            .into_any_element()
    }

    fn render_usage_breakdown(&self, report: &UsageReport, cx: &mut Context<Self>) -> Div {
        let page = &self.usage_overview.page;
        let by_time = page.by_time;
        let tokens = page.metric == Metric::Tokens;
        let time = if page.range == UsageRange::Day {
            "Hour"
        } else {
            "Day"
        };
        let toggle = h_flex()
            .gap_1()
            .child(div().flex_1().font_semibold().child("Breakdown"))
            .child(choice(
                "usage-by-model",
                "Model",
                !by_time,
                cx,
                |this, cx| {
                    this.usage_overview.page.by_time = false;
                    cx.notify();
                },
            ))
            .child(choice("usage-by-time", time, by_time, cx, |this, cx| {
                this.usage_overview.page.by_time = true;
                cx.notify();
            }));
        let table = card(cx).child(toggle);
        if report.models.is_empty() {
            return table.child(muted("No activity in this window.", cx));
        }
        let number = |text: String| div().w(px(96.)).flex_none().text_right().child(text);
        if by_time {
            let providers: Vec<_> = report.providers.iter().map(|p| p.provider).collect();
            let header = h_flex()
                .gap_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().child(time))
                .children(providers.iter().map(|p| number(p.label().to_owned())))
                .child(number("Total".into()))
                .child(number("Tokens".into()));
            let rows = report.periods.iter().rev().filter_map(|period| {
                let sum = |provider: Option<UsageProvider>| {
                    period
                        .models
                        .iter()
                        .zip(&report.models)
                        .filter(|(_, model)| provider.is_none_or(|p| model.provider == p))
                        .fold((0., 0u64), |sum, (cell, _)| {
                            (sum.0 + cell.0, sum.1.saturating_add(cell.1))
                        })
                };
                let value = |(cost, count): (f64, u64)| {
                    if tokens {
                        format_tokens(count)
                    } else {
                        format_usd(cost)
                    }
                };
                let total = sum(None);
                (total.1 > 0).then(|| {
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(period.label.clone()))
                        .children(providers.iter().map(|p| number(value(sum(Some(*p))))))
                        .child(number(format_usd(total.0)))
                        .child(number(format_tokens(total.1)))
                })
            });
            return table.child(header).children(rows);
        }
        let total_tokens = report.totals.tokens.total();
        let header = h_flex()
            .gap_2()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(div().w(px(24.)).child("#"))
            .child(div().flex_1().child("Model"))
            .child(number("Cost".into()))
            .child(number("Share".into()))
            .child(number("Tokens".into()))
            .child(div().w(px(128.)).flex_none());
        let colors = model_colors(report, cx);
        let rows = report.models.iter().enumerate().map(|(rank, model)| {
            let share = if tokens {
                ratio(model.tokens as f64, total_tokens as f64)
            } else {
                ratio(model.cost, report.totals.cost)
            };
            let (name, provider) = (model.model.clone(), model.provider);
            let sources = model.sources.clone();
            let priced = name.clone();
            h_flex()
                .id(SharedString::from(format!("usage-model-{rank}")))
                .gap_2()
                .child(div().w(px(24.)).child(format!("{}", rank + 1)))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(div().size_2().rounded_full().bg(colors[rank]))
                        .child(div().min_w_0().truncate().child(model.model.clone()))
                        .child(muted(model.provider.label(), cx)),
                )
                .child(number(if model.unpriced() {
                    "Unpriced".into()
                } else {
                    format_usd(model.cost)
                }))
                .child(number(format_percent(share)))
                .child(number(format_tokens(model.tokens)))
                .child(
                    h_flex()
                        .w(px(128.))
                        .flex_none()
                        .justify_end()
                        .gap_1()
                        .when(model.unpriced_records > 0, |row| {
                            row.child(
                                Button::new(SharedString::from(format!("usage-price-{rank}")))
                                    .outline()
                                    .xsmall()
                                    .label("Set price")
                                    .accessibility_label(format!("Set price for {priced}"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_usage_prices(Some(priced.clone()), window, cx)
                                    })),
                            )
                        })
                        .child(
                            Button::new(SharedString::from(format!("usage-hide-{rank}")))
                                .ghost()
                                .xsmall()
                                .label("Hide")
                                .accessibility_label(format!("Hide {name}"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.change_usage_settings(
                                        |s| s.model_filter.hide(provider, &sources),
                                        cx,
                                    );
                                })),
                        ),
                )
        });
        table.child(header).children(rows)
    }
}

fn sessions(count: usize) -> String {
    format!("{count} session{}", if count == 1 { "" } else { "s" })
}

fn ratio(part: f64, whole: f64) -> f64 {
    if whole > 0. { part / whole } else { 0. }
}

/// Stacked bars, one per day or hour, coloured by model.
fn usage_chart(report: &UsageReport, tokens: bool, cx: &App) -> Stateful<Div> {
    let value = |cell: &(f64, u64)| if tokens { cell.1 as f64 } else { cell.0 };
    let peak = report
        .periods
        .iter()
        .map(|p| p.models.iter().map(value).sum::<f64>())
        .fold(0., f64::max);
    let colors = model_colors(report, cx);
    let other = other_fill(cx);
    let bars = report.periods.iter().enumerate().map(|(ix, period)| {
        let total: f64 = period.models.iter().map(value).sum();
        let rest: f64 = period.models.iter().skip(CHART_MODELS).map(value).sum();
        let segments = period
            .models
            .iter()
            .take(CHART_MODELS)
            .map(value)
            .chain((period.models.len() > CHART_MODELS).then_some(rest))
            .enumerate()
            .filter(|(_, part)| *part > 0.)
            .map(|(rank, part)| {
                div()
                    .w_full()
                    .flex_none()
                    .h(px((ratio(part, peak) as f32 * CHART_HEIGHT).max(1.)))
                    .bg(colors
                        .get(rank)
                        .filter(|_| rank < CHART_MODELS)
                        .copied()
                        .unwrap_or(other))
            });
        let text = if tokens {
            format!("{}: {} tokens", period.label, format_tokens(total as u64))
        } else {
            format!("{}: {}", period.label, format_usd(total))
        };
        let tip = text.clone();
        v_flex()
            .id(("usage-bar", ix))
            .aria_label(text)
            .flex_1()
            .h(px(CHART_HEIGHT))
            // The largest model sits at the bottom.
            .flex_col_reverse()
            .children(segments)
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
    });
    let ends = report
        .periods
        .first()
        .zip(report.periods.last())
        .map(|(first, last)| {
            h_flex()
                .justify_between()
                .child(muted(first.label.clone(), cx))
                .child(muted(last.label.clone(), cx))
        });
    let legend = h_flex().flex_wrap().gap_3().children(
        report
            .models
            .iter()
            .map(|m| m.model.clone())
            .take(CHART_MODELS)
            .chain((report.models.len() > CHART_MODELS).then(|| "Other".to_owned()))
            .enumerate()
            .map(|(rank, name)| {
                h_flex()
                    .gap_1()
                    .child(
                        div().size_2().rounded_full().bg(colors
                            .get(rank)
                            .filter(|_| rank < CHART_MODELS)
                            .copied()
                            .unwrap_or(other)),
                    )
                    .child(muted(name, cx))
            }),
    );
    v_flex()
        .id("usage-chart")
        .gap_2()
        .child(h_flex().items_end().gap(px(2.)).children(bars))
        .children(ends)
        .child(legend)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

    // Access is only ever denied here: allowing it would read this machine's
    // own histories.
    #[gpui_kit::test]
    fn the_page_asks_first_then_answers_to_its_keys(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        engine
            .create_thread(&project.id, "Offline fixture", Isolation::ProjectRoot)
            .unwrap();
        cx.update(gpui_kit::init);
        cx.update(crate::workspace::init);
        let mut workspace = None;
        let window = cx.open_window(size(px(900.), px(700.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            w.click("open-usage-overview", app);
            w.render_frame(app);
            assert!(engine.settings().unwrap().usage.unasked().len() == 4);
            w.click("usage-deny", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            let usage = engine.settings().unwrap().usage;
            assert!(usage.unasked().is_empty());
            assert!(!usage.allowed(UsageProvider::Claude));
            let page = |app: &App| {
                let page = &workspace.read(app).usage_overview.page;
                (page.metric, page.range)
            };
            assert_eq!(page(app), (Metric::Cost, UsageRange::Month));
            w.press("t", app);
            w.press(&format!("{main}-shift-1"), app);
            assert_eq!(page(app), (Metric::Tokens, UsageRange::Day));
            w.press("l", app);
            assert_eq!(page(app).0, Metric::Limits);
            w.press("c", app);
            w.press(&format!("{main}-shift-4"), app);
            assert_eq!(page(app), (Metric::Cost, UsageRange::Quarter));
            w.press("escape", app);
            // Back to whatever was open before.
            assert!(workspace.read(app).panel != Panel::Usage);
            w.render_frame(app);
            w.press(&format!("{main}-u"), app);
            assert!(workspace.read(app).panel == Panel::Usage);
            // Opened from Settings, Esc goes back to Settings.
            workspace.update(app, |this, cx| {
                this.close_usage(w, cx);
                this.open_settings(w, cx);
                this.open_usage(w, cx);
                this.close_usage(w, cx);
                assert!(this.panel == Panel::Settings);
            });
        })
        .unwrap();
    }
}
