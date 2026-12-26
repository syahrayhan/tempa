//! T3's fallback model: a new chat whose default model's provider is out of
//! usage starts on another one, as long as the user has picked nothing for it.

use super::resume::wait_label;
use super::turn::chat_pick_key;
use super::*;
use perihelion_engine::{LimitHit, ProviderUsage, used_up_window};
use time::OffsetDateTime;

/// A model as the composer holds it: the agent and the model picked on it.
type Pick = (usize, Option<String>);

#[derive(Default)]
pub(super) struct ModelFallback {
    shown: Option<Shown>,
    /// Models a turn found out of usage, by provider scope and model.
    hits: HashMap<(String, String), Hit>,
    /// Notices closed, by provider scope and reset time.
    dismissed: HashSet<(String, Option<i64>)>,
}

struct Hit {
    /// When the model reopens.
    until: i64,
    /// When the turn was stopped: a later reading knows better.
    noted: OffsetDateTime,
}

struct Shown {
    thread: ThreadId,
    default: Pick,
    pick: Pick,
    /// The default provider's scope and, in seconds, when it reopens.
    scope: String,
    resets_at: Option<i64>,
}

/// Nothing was sent in it.
fn unused(open: &OpenThread) -> bool {
    open.thread.active_session_id.is_none() && open.items.is_empty() && open.running.is_none()
}

impl Workspace {
    /// The open chat is on the fallback for want of a pick of its own, so
    /// leaving it keeps none.
    pub(super) fn on_model_fallback(&self) -> bool {
        self.open.as_ref().is_some_and(|open| {
            unused(open)
                && self.model_fallback.shown.as_ref().is_some_and(|shown| {
                    shown.thread == open.thread.id
                        && shown.pick == (self.agent_ix, self.selected_model.clone())
                })
        })
    }

    /// After a turn: notes a provider that a limit stopped, or that works.
    pub(super) fn note_provider_limit(&mut self, thread: &ThreadId, hit: Option<&LimitHit>) {
        let store = self.engine.store();
        let session = store
            .latest_run(thread)
            .ok()
            .flatten()
            .and_then(|run| store.get_session(&run.session_id).ok().flatten());
        let Some(key) = session.map(|session| (session.provider_scope(), session.model)) else {
            return;
        };
        match hit.map(|hit| hit.resets_at) {
            Some(Some(until)) => {
                let noted = OffsetDateTime::now_utc();
                self.model_fallback.hits.insert(key, Hit { until, noted });
            }
            // A stop with no reset time would never be known to lift.
            Some(None) => {}
            None => {
                self.model_fallback.hits.remove(&key);
            }
        }
    }

    /// Puts the open chat on the fallback model, or back on the default, as
    /// the limits stand now.
    pub(super) fn settle_model_fallback(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread = open.thread.id.clone();
        let was = self
            .model_fallback
            .shown
            .take_if(|shown| shown.thread == thread);
        let picked = self
            .engine
            .store()
            .get_setting(&chat_pick_key(&thread))
            .map_or(true, |stored| stored.is_some());
        if !unused(open) || picked || self.holding_send() || self.blocked_named_scope.is_some() {
            return;
        }
        let Some(default) = self.default_pick(&thread) else {
            return;
        };
        let current = (self.agent_ix, self.selected_model.clone());
        // Something else chose this chat's model.
        if current != default && was.as_ref().is_none_or(|was| was.pick != current) {
            return;
        }
        let next = self.fallback_for(&thread, &default, cx);
        let target = next.as_ref().map_or(&default, |next| &next.pick);
        if current != *target {
            (self.agent_ix, self.selected_model) = target.clone();
            self.selected_options.clear();
            self.ensure_model_list(cx);
            cx.notify();
        }
        self.model_fallback.shown = next;
    }

    /// What a chat with no pick of its own starts on.
    fn default_pick(&self, thread: &ThreadId) -> Option<Pick> {
        if let Some(default) = self.engine.new_chat_project_default(thread).ok()? {
            let scope = default.scope();
            let ix = self
                .agents
                .iter()
                .position(|agent| agent.provider_scope() == scope)?;
            return Some((ix, default.model));
        }
        let ix = default_agent_ix(&self.settings, &self.agents, &self.off_providers);
        let scope = self.agents.get(ix)?.provider_scope();
        let model = (self.settings.default_provider_id.as_deref() == Some(scope.as_str()))
            .then(|| self.settings.default_model_id.clone())
            .flatten();
        Some((ix, model))
    }

    /// The fallback that stands in for `default`, if it has to and can.
    fn fallback_for(
        &mut self,
        thread: &ThreadId,
        default: &Pick,
        cx: &mut Context<Self>,
    ) -> Option<Shown> {
        let fallback = self.settings.fallback_model.clone()?;
        let ix = self
            .agents
            .iter()
            .position(|agent| agent.provider_scope() == fallback.scope)?;
        let first = self.agents.get(default.0)?.clone();
        let other = self.agents[ix].clone();
        self.refresh_limits_of(&first, cx);
        self.refresh_limits_of(&other, cx);
        let resets_at = self.used_up(&first, default.1.as_deref())?;
        let listed = |id: &str| {
            let known = self.known_models(&other);
            other.models.iter().any(|model| model.id == id)
                || known.is_empty()
                || known.iter().any(|(known, _)| known == id)
        };
        let usable = other.available
            && !other.needs_account
            && !self.off_here(&other)
            && !self.signed_out(&other)
            && self.composer_scopes.contains(&fallback.scope)
            && fallback.model.as_deref().is_none_or(listed)
            && self.used_up(&other, fallback.model.as_deref()).is_none();
        usable.then(|| Shown {
            thread: thread.clone(),
            default: default.clone(),
            pick: (ix, fallback.model),
            scope: first.provider_scope(),
            resets_at,
        })
    }

    /// Whether `model` of `agent` is out of usage, and until when in seconds.
    fn used_up(&self, agent: &AgentChoice, model: Option<&str>) -> Option<Option<i64>> {
        let now = now_ms();
        let reading = self.limits_reading_at(agent);
        let window = reading
            .and_then(|(_, reading)| used_up_window(&agent.provider, reading, model, now / 1000));
        let key = (
            agent.provider_scope(),
            model.unwrap_or(&agent.model).to_owned(),
        );
        if let Some(hit) = self.model_fallback.hits.get(&key)
            && hit.until > now
        {
            let room = window.is_none()
                && reading.is_some_and(|(at, reading)| {
                    at > hit.noted && matches!(reading, ProviderUsage::Reported { .. })
                });
            if !room {
                return Some(Some(hit.until / 1000));
            }
        }
        window
    }

    /// The composer notice that says the chat is on the fallback model.
    pub(super) fn render_model_fallback(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let shown = self
            .model_fallback
            .shown
            .as_ref()
            .filter(|shown| shown.thread == open.thread.id && self.on_model_fallback())?;
        let key = (shown.scope.clone(), shown.resets_at);
        if self.model_fallback.dismissed.contains(&key) {
            return None;
        }
        let name = |(ix, model): &Pick| -> Option<String> {
            let agent = self.agents.get(*ix)?;
            let Some(id) = model else {
                return Some(agent.label.clone());
            };
            agent
                .models
                .iter()
                .find(|known| known.id == *id)
                .map(|known| known.label.clone())
                .or_else(|| {
                    let known = self.known_models(agent);
                    known.into_iter().find(|k| k.0 == *id).map(|k| k.1)
                })
                .or_else(|| Some(model_label(id)))
        };
        let provider = &self.agents.get(shown.default.0)?.label;
        let resets = shown.resets_at.map_or_else(String::new, |at| {
            format!(" · resets {}", wait_label(at * 1000 - now_ms()))
        });
        let default_model = name(&shown.default)?;
        let palette = theme::palette(cx);
        let (default, thread) = (shown.default.clone(), shown.thread.clone());
        Some(
            h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .flex_wrap()
                .text_xs()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .child(Icon::new(IconName::Info).xsmall())
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(200.))
                        .child(
                            div()
                                .truncate()
                                .child(format!("Using {}", name(&shown.pick)?)),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_color(palette.text_secondary)
                                .child(format!("{provider} is out of usage{resets}")),
                        ),
                )
                .child(
                    Button::new("use-default-model")
                        .ghost()
                        .xsmall()
                        .label(format!("Use {default_model}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.use_default_model(&thread, default.clone(), cx)
                        })),
                )
                .child(
                    Button::new("dismiss-model-fallback")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .accessibility_label("Dismiss fallback model notice")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.model_fallback.dismissed.insert(key.clone());
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// "Use {model}": the user's own pick, so the fallback keeps off this chat.
    fn use_default_model(&mut self, thread: &ThreadId, default: Pick, cx: &mut Context<Self>) {
        if self
            .open
            .as_ref()
            .is_none_or(|open| open.thread.id != *thread)
        {
            return;
        }
        (self.agent_ix, self.selected_model) = default;
        self.selected_options.clear();
        self.model_fallback.shown = None;
        self.ensure_model_list(cx);
        self.save_chat_pick();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::memory_window;
    use super::*;
    use gpui_kit::TestAppContext;
    use perihelion_engine::TaskAgent;

    #[gpui_kit::test]
    fn a_new_chat_of_a_spent_provider_starts_on_the_fallback(cx: &mut TestAppContext) {
        let (owner, window, threads, _dirs) = memory_window(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                let base = this.agents[this.agent_ix].clone();
                this.agents = ["alpha", "beta"]
                    .map(|name| AgentChoice {
                        id: name.into(),
                        label: name.into(),
                        provider: name.into(),
                        available: true,
                        needs_account: false,
                        account: None,
                        ..base.clone()
                    })
                    .into();
                this.composer_scopes = ["alpha".into(), "beta".into()].into();
                this.settings.default_provider_id = Some("alpha".into());
                this.settings.fallback_model = Some(TaskAgent {
                    scope: "beta".into(),
                    model: Some("second".into()),
                });
                this.agents[1].models.clear();
                this.open_thread(&threads[0], window, cx);
                assert_eq!(this.agent_ix, 0, "nothing is used up");
                let agents = this.agents.clone();
                let key = |scope: &str| {
                    let ix = usize::from(scope == "beta");
                    let model = if ix == 1 { "second" } else { &agents[0].model };
                    (scope.to_owned(), model.to_owned())
                };
                let hit = || Hit {
                    until: now_ms() + 60_000,
                    noted: OffsetDateTime::now_utc(),
                };

                this.model_fallback.hits.insert(key("alpha"), hit());
                this.settle_model_fallback(cx);
                assert_eq!(this.agent_ix, 1);
                assert_eq!(this.selected_model.as_deref(), Some("second"));
                assert!(this.on_model_fallback());

                // Spent too: back to the default.
                this.model_fallback.hits.insert(key("beta"), hit());
                this.settle_model_fallback(cx);
                assert_eq!(this.agent_ix, 0);
                assert!(!this.on_model_fallback());

                this.model_fallback.hits.remove(&key("beta"));
                this.settle_model_fallback(cx);
                assert_eq!(this.agent_ix, 1);
                // The user's pick stays, whatever the limits say.
                let open = this.open.as_ref().unwrap().thread.id.clone();
                this.use_default_model(&open, (0, None), cx);
                this.settle_model_fallback(cx);
                assert_eq!(this.agent_ix, 0);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_limit_stops_its_model_until_a_reading_shows_room(cx: &mut TestAppContext) {
        let (owner, window, threads, _dirs) = memory_window(cx, &["One", "Two"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                let base = this.agents[this.agent_ix].clone();
                this.agents = ["alpha", "beta"]
                    .map(|name| AgentChoice {
                        id: name.into(),
                        label: name.into(),
                        provider: name.into(),
                        available: true,
                        needs_account: false,
                        account: None,
                        ..base.clone()
                    })
                    .into();
                this.composer_scopes = ["alpha".into(), "beta".into()].into();
                this.settings.default_provider_id = Some("alpha".into());
                this.settings.default_model_id = Some("first".into());
                this.settings.fallback_model = Some(TaskAgent {
                    scope: "beta".into(),
                    model: None,
                });
                this.agents[1].models.clear();
                this.open_thread(&threads[0], window, cx);
                // Opening the same chat again keeps the pick it had.
                this.selected_model = Some("first".into());
                // A turn of another chat on `model` that a limit stopped.
                let mut turn = |this: &mut Workspace, model: &str| {
                    let choice = this.agents[0].with_model(model);
                    let plan = this
                        .engine
                        .begin_turn(&threads[1], &choice, "x", false)
                        .unwrap();
                    let store = this.engine.store();
                    store
                        .finish_run(&plan.run.id, perihelion_core::RunStatus::Failed, now_ms())
                        .unwrap();
                    let hit = LimitHit {
                        resets_at: Some(now_ms() + 60_000),
                        message: "usage limit".into(),
                    };
                    this.note_provider_limit(&threads[1], Some(&hit));
                    this.settle_model_fallback(cx);
                };
                turn(this, "other");
                assert_eq!(this.agent_ix, 0, "only the other model is out");
                turn(this, "first");
                assert_eq!(this.agent_ix, 1);
                let room = |after: i64| {
                    let at = time::OffsetDateTime::now_utc() + time::Duration::seconds(after);
                    let window = perihelion_engine::UsageWindow {
                        label: "Session".into(),
                        amount: perihelion_engine::UsageAmount::UsedPercent(10.),
                        window_minutes: None,
                        resets_at: None,
                    };
                    let reading = perihelion_engine::ProviderUsage::Reported {
                        source: "test",
                        windows: vec![window],
                        credits: None,
                    };
                    (at, reading)
                };
                let key = ("alpha".to_owned(), None);
                this.usage_overview.readings.insert(key.clone(), room(-60));
                this.settle_model_fallback(cx);
                assert_eq!(this.agent_ix, 1, "an older reading says nothing");
                this.usage_overview.readings.insert(key, room(5));
                this.settle_model_fallback(cx);
                assert_eq!(this.agent_ix, 0);
            });
        })
        .unwrap();
    }
}
