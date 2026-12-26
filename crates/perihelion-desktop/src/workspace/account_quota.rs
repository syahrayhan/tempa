//! Account quotas are read only on request from the active profile's existing ACP connection.
use super::usage_overview::share_text;
use super::*;
use perihelion_acp::{AccountQuotaError, AccountQuotaSnapshot};
use perihelion_engine::ProviderAccount;
use std::sync::Arc;
use time::OffsetDateTime;

pub(super) struct LiveQuota {
    account: ProviderAccount,
    dir: std::path::PathBuf,
    guard: Arc<std::fs::File>,
    pub(super) loading: bool,
    expanded: bool,
    pub(super) error: Option<AccountQuotaError>,
    pub(super) checked_at: Option<OffsetDateTime>,
}

impl LiveQuota {
    /// No shell logins, custom commands, or extra CLI flags. Capture directory
    /// metadata only, before opening the connection for this explicit account.
    pub(super) fn bind(choice: &AgentChoice, engine: &Engine) -> Option<Self> {
        let account = choice.account.as_ref()?;
        if choice.provider != account.provider_id || choice.needs_account || !choice.enabled {
            return None;
        }
        let mut official = perihelion_acp::presets()
            .into_iter()
            .find(|p| p.id == choice.provider)?
            .launch;
        let dir = engine.provider_account_dir(account).ok()?;
        perihelion_acp::isolate(
            &choice.provider,
            &mut official,
            &perihelion_acp::Profile {
                dir: Some(&dir),
                mode: perihelion_acp::AuthMode::OfficialCli,
            },
        );
        if (official.program, official.args, official.env)
            != (
                choice.launch.program.clone(),
                choice.launch.args.clone(),
                choice.launch.env.clone(),
            )
        {
            return None;
        }
        let guard = Arc::new(std::fs::File::open(&dir).ok()?);
        if !same_dir(&guard, &dir) {
            return None;
        }
        Some(Self {
            account: account.clone(),
            dir,
            guard,
            loading: false,
            expanded: false,
            error: None,
            checked_at: None,
        })
    }

    pub(super) fn scope(&self) -> String {
        perihelion_core::provider_scope(&self.account.provider_id, Some(&self.account.id))
    }

    pub(super) fn current(&self, choice: &AgentChoice) -> bool {
        self.matches(choice) && same_dir(&self.guard, &self.dir)
    }

    fn matches(&self, choice: &AgentChoice) -> bool {
        choice.provider == self.account.provider_id
            && choice.account.as_ref().is_some_and(|a| {
                a.provider_id == self.account.provider_id && a.id == self.account.id
            })
    }
}

// A held directory is never recycled while this live connection owns it.
#[cfg(unix)]
fn same_dir(file: &std::fs::File, dir: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    file.metadata()
        .ok()
        .zip(std::fs::symlink_metadata(dir).ok())
        .is_some_and(|(old, new)| {
            old.is_dir() && new.is_dir() && (old.dev(), old.ino()) == (new.dev(), new.ino())
        })
}
#[cfg(not(unix))]
fn same_dir(_: &std::fs::File, _: &std::path::Path) -> bool {
    false
}

fn lines(s: &AccountQuotaSnapshot, consumed: bool) -> Vec<String> {
    let mut out = vec![];
    for p in &s.pools {
        let name = p.label.as_ref().unwrap_or(&p.pool_id);
        if p.meters.is_empty() {
            out.push(format!(
                "{name}: {}",
                p.state.as_deref().unwrap_or("no reading")
            ));
        }
        for m in &p.meters {
            let unit = m.unit.as_deref().unwrap_or("");
            let mut parts = vec![];
            if let Some(share) = m.used_percent.and_then(|used| share_text(used, consumed)) {
                parts.push(share);
            }
            match (m.used, m.limit) {
                (Some(u), Some(l)) => parts.push(format!("{u}/{l} {unit}")),
                (Some(u), None) => parts.push(format!("{u} {unit} used")),
                (None, Some(l)) => parts.push(format!("limit {l} {unit}")),
                _ => {}
            }
            if let Some(r) = m.remaining {
                parts.push(format!("{r} {unit} left"));
            }
            if let Some(reset) = &m.resets_at {
                parts.push(format!("resets {reset}"));
            }
            if parts.is_empty() {
                parts.push(m.status.clone().unwrap_or_else(|| "no reading".into()));
            }
            out.push(format!(
                "{name} · {}: {}",
                m.label.as_ref().unwrap_or(&m.meter_id),
                parts.join(", ")
            ));
        }
    }
    out
}

impl Workspace {
    pub(super) fn render_live_quota(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let choice = self.agents.get(self.agent_ix)?;
        let live = self.active_live()?;
        let binding = live.quota.as_ref()?;
        if !binding.matches(choice)
            || !self.quota_allowed(&choice.provider_scope())
            || !live.connection.can_read_account_quota()
            || live.native.is_none()
        {
            return None;
        }
        let (label, details) = if binding.loading {
            ("Checking quota…", "Reading the connected account")
        } else if binding.error.is_some() {
            (
                "Retry account quota",
                "Try reading the connected account again",
            )
        } else if binding.expanded {
            (
                "Refresh account quota",
                "Check again without sending a model prompt",
            )
        } else {
            (
                "Account quota",
                "Read limits from this connected account without starting a model turn",
            )
        };
        Some(
            Button::new("live-account-quota")
                .ghost()
                .xsmall()
                .label(label)
                .tooltip(details)
                .disabled(binding.loading)
                .on_click(cx.listener(|this, _, _, cx| this.refresh_live_quota(cx)))
                .into_any_element(),
        )
    }

    pub(super) fn render_live_quota_details(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let choice = self.agents.get(self.agent_ix)?;
        let live = self.active_live()?;
        let binding = live.quota.as_ref()?;
        if !binding.matches(choice)
            || !binding.expanded
            || !self.quota_allowed(&choice.provider_scope())
            || !live.connection.can_read_account_quota()
        {
            return None;
        }
        let rows = if binding.loading {
            vec!["Checking…".into()]
        } else if let Some(error) = binding.error {
            vec![error.to_string()]
        } else {
            let mut rows = live
                .connection
                .cached_account_quota()
                .as_ref()
                .map(|snapshot| lines(snapshot, self.settings.show_usage_consumed))
                .unwrap_or_default();
            if rows.is_empty() {
                rows.push("No account quota reported.".into());
            }
            rows
        };
        Some(
            v_flex()
                .id("live-account-quota-details")
                .max_h(px(125.))
                .overflow_y_scroll()
                .px_2()
                .py_1()
                .text_xs()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(format!("Account quota · {}", choice.label))
                        .child(
                            Button::new("hide-live-account-quota")
                                .ghost()
                                .xsmall()
                                .label("Hide")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(c) = this.agents.get(this.agent_ix)
                                        && let Some(o) = this.open.as_ref()
                                        && let Some(l) =
                                            this.live.get_mut(&turn::live_key(&o.thread.id, c))
                                        && let Some(b) = l.quota.as_mut()
                                    {
                                        b.expanded = false;
                                        cx.notify();
                                    }
                                })),
                        ),
                )
                .children(rows.into_iter().map(|row| div().child(row)))
                .into_any_element(),
        )
    }

    fn refresh_live_quota(&mut self, cx: &mut Context<Self>) {
        let Some(choice) = self.agents.get(self.agent_ix) else {
            return;
        };
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let key = turn::live_key(&open.thread.id, choice);
        self.refresh_bound_quota(key, true, cx);
    }

    pub(super) fn refresh_bound_quota(
        &mut self,
        key: String,
        expand: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.live.get_mut(&key) else {
            return;
        };
        let Some(binding) = live.quota.as_mut() else {
            return;
        };
        let allowed = self.settings.shows_limits(&binding.scope());
        if !allowed
            || !self.agents.iter().any(|choice| binding.current(choice))
            || binding.loading
            || live.native.is_none()
            || !live.connection.can_read_account_quota()
        {
            return;
        }
        let generation = live.generation;
        let revision = self.quota_profile_revision;
        let account = binding.account.clone();
        let engine = self.engine.clone();
        let dir = binding.dir.clone();
        let guard = binding.guard.clone();
        let connection = live.connection.clone();
        binding.loading = true;
        binding.expanded |= expand;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let valid = || {
                        same_dir(&guard, &dir)
                            && engine
                                .provider_accounts(&account.provider_id)
                                .is_ok_and(|accounts| accounts.iter().any(|a| a.id == account.id))
                    };
                    if !valid() {
                        connection.forget_account_quota();
                        return Err(AccountQuotaError::Disconnected);
                    }
                    let result = connection
                        .read_account_quota(std::time::Duration::from_secs(8))
                        .map(|_| ());
                    if !valid() {
                        connection.forget_account_quota();
                        return Err(AccountQuotaError::Disconnected);
                    }
                    result
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.quota_profile_revision == revision
                    && let Some(live) = this.live.get_mut(&key)
                    && live.generation == generation
                    && let Some(binding) = live.quota.as_mut()
                {
                    binding.loading = false;
                    binding.checked_at = Some(OffsetDateTime::now_utc());
                    binding.error = result.err();
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn quota_rows_never_treat_context_as_quota_or_missing_as_zero() {
        let snapshot=serde_json::from_value(json!({"pools":[{"poolId":"p","label":"Plan","meters":[{"meterId":"5-hour","usedPercent":0,"resetsAt":"2026-12-20T12:00:00Z"},{"meterId":"Balance","remaining":12.5,"unit":"credits"},{"meterId":"unknown"}]}]})).unwrap();
        assert_eq!(
            lines(&snapshot, true),
            [
                "Plan · 5-hour: 0% used, resets 2026-12-20T12:00:00Z",
                "Plan · Balance: 12.5 credits left",
                "Plan · unknown: no reading"
            ]
        );
    }
    #[cfg(unix)]
    #[gpui_kit::test]
    fn live_account_quota_click_refreshes_without_starting_a_turn(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{base::Root, size, test::TestWindowExt as _};
        let data = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Quota fixture", Isolation::ProjectRoot)
            .unwrap();
        let account = engine
            .add_provider_account("claude-code", "Fixture")
            .unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache:{}", agent.provider),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        let choice = engine
            .workspace_agents()
            .into_iter()
            .find(|c| c.account.as_ref() == Some(&account))
            .unwrap();
        let binding = LiveQuota::bind(&choice, &engine).unwrap();
        // A deterministic offline agent. Reject any second request other than quota/status.
        let script = r#"IFS= read -r init || exit 1
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"quota":{}}}}'
IFS= read -r request || exit 1
case "$request" in *'"method":"quota/status"'*) ;; *) exit 1 ;; esac
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"pools":[{"poolId":"fixture","meters":[{"meterId":"weekly","usedPercent":42}]}]}}'
while IFS= read -r more; do exit 1; done"#;
        let (conn, _events) = AgentConnection::spawn(
            perihelion_acp::AgentLaunch {
                name: "test-only".into(),
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                ..Default::default()
            },
            project_dir.path().into(),
            Default::default(),
        )
        .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, cx| {
            let entity = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            entity.update(cx, |w, cx| {
                w.agent_ix = w.agents.iter().position(|a| a.id == choice.id).unwrap();
                let key = turn::live_key(&thread.id, &choice);
                w.live.insert(
                    key,
                    Live {
                        quota: Some(binding),
                        connection: conn.clone(),
                        generation: 1,
                        thread_id: thread.id.clone(),
                        native: Some("existing-session".into()),
                        recorder: None,
                        stop_requested: false,
                        pending_prompt: None,
                        picking: None,
                        held_for_plan: false,
                        submitted_draft: None,
                        pending_images: vec![],
                        answered: Default::default(),
                        provider: choice.provider.clone(),
                        mcp: Default::default(),
                        tool_changes: Default::default(),
                        tool_subjects: Default::default(),
                        push_hook: None,
                        workdir: project_dir.path().into(),
                        session_config: None,
                        mode: Default::default(),
                        model: None,
                        options: vec![],
                    },
                );
                cx.notify();
            });
            owner = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            assert!(window.try_find("hide-live-account-quota").is_none());
            if window.try_find("details-card").is_none() {
                window.click("toggle-details", app);
            }
            window.render_frame(app);
            // Not asked yet: no button, and a refresh sends nothing.
            assert!(window.try_find("live-account-quota").is_none());
            owner.update(app, |w, cx| {
                let key = w.live.keys().next().unwrap().clone();
                w.refresh_bound_quota(key, false, cx);
                assert!(!w.live.values().any(|l| l.quota.as_ref().unwrap().loading));
                w.engine
                    .update_usage_settings(|usage| {
                        usage.access.insert("claude-code".into(), true);
                    })
                    .unwrap();
                w.sync_usage_access(cx).unwrap();
            });
            window.render_frame(app);
            window.click("live-account-quota", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            conn.cached_account_quota().unwrap().pools[0].meters[0].used_percent,
            Some(42.0)
        );
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            assert!(
                owner
                    .read(app)
                    .active_live()
                    .unwrap()
                    .quota
                    .as_ref()
                    .unwrap()
                    .expanded
            );
            assert!(window.try_find("hide-live-account-quota").is_some());
            window.click("hide-live-account-quota", app);
            assert!(window.try_find("hide-live-account-quota").is_none());
            owner.update(app, |w, cx| {
                w.reload_agents();
                cx.notify();
            });
            window.render_frame(app);
            assert!(window.try_find("live-account-quota").is_none());
        })
        .unwrap();
        assert!(conn.cached_account_quota().is_none());
        conn.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn explicit_account_binding_is_not_reusable_or_overridable() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(tmp.path()).unwrap();
        let one = engine.add_provider_account("claude-code", "A").unwrap();
        let two = engine.add_provider_account("claude-code", "B").unwrap();
        let choices = engine.workspace_agents();
        let pick = |id: &str| {
            choices
                .iter()
                .find(|c| {
                    c.account
                        .as_ref()
                        .is_some_and(|a| a.provider_id == "claude-code" && a.id == id)
                })
                .unwrap()
        };
        let a = pick(&one.id);
        let b = pick(&two.id);
        let bound = LiveQuota::bind(a, &engine).unwrap();
        assert!(bound.matches(a));
        assert!(!bound.matches(b));
        let mut custom = a.clone();
        custom.launch.args.push("custom".into());
        assert!(LiveQuota::bind(&custom, &engine).is_none());
        let mut unbound = a.clone();
        unbound.account = None;
        assert!(LiveQuota::bind(&unbound, &engine).is_none());
        engine
            .remove_provider_account("claude-code", &one.id)
            .unwrap();
        std::fs::create_dir_all(&bound.dir).unwrap();
        assert!(!same_dir(&bound.guard, &bound.dir));
    }
}
