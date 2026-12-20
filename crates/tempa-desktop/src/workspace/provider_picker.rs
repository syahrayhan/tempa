//! Composer eligibility is deliberately separate from the installation/setup catalog.
//! No credentials, account labels from status output, or auth decisions are persisted.
use super::*;
use tempa_acp::{AuthMode, AuthStatus, Profile};

pub(super) struct Catalog {
    pub(super) all: Vec<AgentChoice>,
    manual: HashSet<String>,
    signed_in: HashSet<String>,
    auth_required: HashSet<String>,
    revision: u64,
    /// A Settings result is newer than the discovery run it supersedes.
    observed: HashSet<String>,
}

impl Catalog {
    pub(super) fn load(engine: &Engine) -> Self {
        let manual = engine
            .custom_providers()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| {
                c.enabled
                    && c.registry.is_none()
                    && !tempa_acp::presets().iter().any(|p| p.id == c.id)
            })
            .map(|c| c.id)
            .collect();
        Self {
            all: engine.workspace_agents(),
            manual,
            signed_in: HashSet::new(),
            auth_required: HashSet::new(),
            revision: 0,
            observed: HashSet::new(),
        }
    }

    pub(super) fn reload(&mut self, engine: &Engine) {
        let revision = self.revision.wrapping_add(1);
        *self = Self::load(engine);
        self.revision = revision;
    }

    pub(super) fn is_manual(&self, provider: &str) -> bool {
        self.manual.contains(provider)
    }

    fn verifiable(choice: &AgentChoice) -> bool {
        // Named AGY relies on the scoped official CLI workflow, never a
        // global status check or credential presence on its own.
        matches!(
            choice.provider.as_str(),
            "claude-code" | "codex" | "kiro" | "cursor"
        ) || (choice.provider == "antigravity"
            && choice.account.is_some()
            && tempa_acp::antigravity_profile_contracts_available())
    }

    fn set_status(&mut self, scope: &str, status: Option<&AuthStatus>) {
        if matches!(status, Some(AuthStatus::SignedIn { .. }))
            && self.all.iter().any(|c| {
                c.provider_scope() == scope
                    && c.available
                    && !c.needs_account
                    && Self::verifiable(c)
            })
        {
            self.signed_in.insert(scope.to_owned());
        } else {
            self.signed_in.remove(scope);
        }
    }

    pub(super) fn permits(&self, choice: &AgentChoice) -> bool {
        choice.available
            && (choice.provider != "antigravity"
                || tempa_acp::antigravity_profile_contracts_available())
            && !self.auth_required.contains(&choice.provider_scope())
            && !choice.needs_account
            && self.all.iter().any(|current| {
                current.available
                    && !current.needs_account
                    && current.provider == choice.provider
                    && current.account_id() == choice.account_id()
                    && current.launch == choice.launch
            })
            && (choice.offline
                || self.manual.contains(&choice.provider)
                || self.signed_in.contains(&choice.provider_scope()))
    }

    fn choices(&self, demo: bool, bound: Option<&str>) -> Vec<AgentChoice> {
        self.all
            .iter()
            .filter(|a| {
                (!a.offline || demo || Some(a.provider.as_str()) == bound) && self.permits(a)
            })
            .cloned()
            .collect()
    }

    fn discovery(&mut self, revision: u64, scope: &str, status: &AuthStatus) -> bool {
        if revision != self.revision || self.observed.contains(scope) {
            return false;
        }
        self.set_status(scope, Some(status));
        true
    }
}

#[derive(Clone)]
pub(super) struct Probe {
    provider: String,
    program: String,
    dir: Option<PathBuf>,
}

impl Probe {
    fn new(engine: &Engine, choice: &AgentChoice) -> Option<Self> {
        if !choice.available || choice.needs_account || !Catalog::verifiable(choice) {
            return None;
        }
        let preset = tempa_acp::presets()
            .into_iter()
            .find(|p| p.id == choice.provider)?;
        let program = if preset.launch.program == "npx" {
            preset.cli
        } else {
            choice.launch.program.clone()
        };
        let dir = match &choice.account {
            Some(account) => Some(engine.provider_account_dir(account).ok()?),
            None if tempa_engine::is_managed_provider(&choice.provider) => return None,
            None => None,
        };
        Some(Self {
            provider: choice.provider.clone(),
            program,
            dir,
        })
    }

    /// One bounded, read-only check before starting a named provider. An old
    /// positive in the picker cannot send a message after external CLI logout.
    pub(super) fn ready_for_send(engine: &Engine, choice: &AgentChoice) -> bool {
        if engine.validated_account_launch(choice).is_err() {
            return false;
        }
        !Catalog::verifiable(choice)
            || Self::new(engine, choice)
                .is_some_and(|probe| matches!(probe.read(), AuthStatus::SignedIn { .. }))
    }

    fn read(&self) -> AuthStatus {
        match tempa_acp::resolve_program(&self.program) {
            Some(cli) => tempa_acp::status(
                &self.provider,
                &cli,
                &Profile {
                    dir: self.dir.as_deref(),
                    mode: AuthMode::OfficialCli,
                },
                Duration::from_secs(8),
            ),
            None => AuthStatus::Unknown {
                reason: "CLI unavailable".into(),
            },
        }
    }
}

impl Workspace {
    pub(super) fn refresh_picker(&mut self) {
        let demo = self.open.as_ref().is_some_and(|o| {
            std::path::Path::new(&o.project.root_path) == self.data_dir.join("demo-project")
        });
        self.agents = self.providers.choices(demo, self.bound_scope.as_deref());
        let preferred = self.settings.default_provider_id.as_deref();
        self.agent_ix = match self.bound_scope.as_deref() {
            Some(scope) => self.agents.iter().position(|a| a.provider_scope() == scope),
            None => preferred
                .and_then(|scope| self.agents.iter().position(|a| a.provider_scope() == scope))
                .or_else(|| {
                    if demo {
                        self.agents.iter().position(|a| a.offline)
                    } else {
                        None
                    }
                })
                .or_else(|| (!self.agents.is_empty()).then_some(0)),
        }
        .unwrap_or(usize::MAX);
    }

    pub(super) fn provider_auth_changed(
        &mut self,
        provider: &str,
        account: Option<&str>,
        status: Option<&AuthStatus>,
        cx: &mut Context<Self>,
    ) {
        let scope = tempa_core::provider_scope(provider, account);
        if account.is_some() {
            self.quota_profile_revision = self.quota_profile_revision.wrapping_add(1);
            if !matches!(status, Some(AuthStatus::SignedIn { .. })) {
                self.live.retain(|key, live| {
                    if key.split_once(':').is_some_and(|(_, bound)| bound == scope)
                        && live.recorder.is_none()
                    {
                        live.connection.shutdown();
                        return false;
                    }
                    true
                });
                self.retire_disconnected_side_scope(&scope);
            }
        }
        if self
            .agents
            .get(self.agent_ix)
            .is_some_and(|a| a.provider_scope() == scope)
            && self.bound_scope.is_none()
            && !matches!(status, Some(AuthStatus::SignedIn { .. }))
        {
            self.bound_scope = Some(scope.clone());
        }
        self.providers.observed.insert(scope.clone());
        self.providers.set_status(&scope, status);
        if self.providers.is_manual(provider) && status.is_none() {
            self.providers.auth_required.insert(scope.clone());
        }
        self.refresh_picker();
        cx.notify();
    }

    pub(super) fn discover_initial_providers(&mut self, cx: &mut Context<Self>) {
        if cfg!(test) {
            return;
        }
        let revision = self.providers.revision;
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let all = cx
                .background_spawn(async move {
                    tempa_acp::login_path();
                    engine.workspace_agents()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.providers.revision == revision {
                    this.providers.all = all;
                    this.refresh_picker();
                    this.check_provider_sign_ins(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn check_provider_sign_ins(&mut self, cx: &mut Context<Self>) {
        // GPUI test cases inject checked states; never ask a workstation's
        // real CLI or read its profile while running the test suite.
        if cfg!(test) {
            return;
        }
        let revision = self.providers.revision;
        for c in &self.providers.all {
            let Some(probe) = Probe::new(&self.engine, c) else {
                continue;
            };
            let scope = c.provider_scope();
            cx.spawn(async move |this, cx| {
                let status = cx.background_spawn(async move { probe.read() }).await;
                let _ = this.update(cx, |this, cx| {
                    if this.providers.discovery(revision, &scope, &status) {
                        this.refresh_picker();
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, test::TestWindowExt as _};
    const SIGNED: AuthStatus = AuthStatus::SignedIn { detail: None };

    #[test]
    fn exact_profile_status_not_presence_controls_eligibility() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = Engine::open(tmp.path()).unwrap();
        let a = engine.add_provider_account("codex", "A").unwrap();
        let b = engine.add_provider_account("codex", "B").unwrap();
        let mut catalog = Catalog::load(&engine);
        for c in &mut catalog.all {
            c.available = true;
        }
        assert!(catalog.choices(false, None).is_empty());
        assert!(catalog.choices(true, None).iter().all(|a| a.offline));
        assert_eq!(catalog.choices(false, Some("tempa-demo")).len(), 1);
        let aa = tempa_core::provider_scope("codex", Some(&a.id));
        let bb = tempa_core::provider_scope("codex", Some(&b.id));
        catalog.set_status(&aa, Some(&SIGNED));
        catalog.set_status(
            &bb,
            Some(&AuthStatus::Unknown {
                reason: "ambiguous".into(),
            }),
        );
        catalog.set_status("codex", Some(&AuthStatus::SignedOut));
        catalog.set_status("opencode", Some(&SIGNED)); // credential count ≠ account proof
        assert_eq!(
            catalog
                .choices(false, None)
                .iter()
                .map(AgentChoice::provider_scope)
                .collect::<Vec<_>>(),
            std::slice::from_ref(&aa)
        );
        catalog.observed.insert(aa.clone());
        catalog.set_status(&aa, None);
        assert!(!catalog.discovery(0, &aa, &SIGNED));
        catalog.reload(&engine);
        assert!(!catalog.discovery(0, &aa, &SIGNED));
        assert!(catalog.choices(false, None).is_empty());
        let c = catalog
            .all
            .iter_mut()
            .find(|c| c.provider_scope() == aa)
            .unwrap();
        c.available = false;
        catalog.set_status(&aa, Some(&SIGNED));
        assert!(catalog.choices(false, None).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn scope_probe_uses_only_seeded_cli_and_named_home() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("mock-status");
        fs::write(&cli, "#!/bin/sh\n[ \"$1 $2\" = 'login status' ] || exit 3\ncase \"$CODEX_HOME\" in */a) echo 'Logged in using ChatGPT';; *) echo 'Not logged in'; exit 1;; esac\n").unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let mut probe = Probe {
            provider: "codex".into(),
            program: cli.to_string_lossy().into(),
            dir: Some(dir.path().join("a")),
        };
        assert!(matches!(probe.read(), AuthStatus::SignedIn { .. }));
        probe.dir = Some(dir.path().join("b"));
        assert_eq!(probe.read(), AuthStatus::SignedOut);
    }

    #[gpui_kit::test]
    fn disconnected_history_never_picks_the_other_login_or_sends(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "History", Isolation::ProjectRoot)
            .unwrap();
        let a = engine.add_provider_account("codex", "A").unwrap();
        let b = engine.add_provider_account("codex", "B").unwrap();
        let prior = engine
            .workspace_agents()
            .into_iter()
            .find(|agent| agent.account_id() == Some(&a.id))
            .unwrap();
        // Record history without starting a provider executable.
        let plan = engine
            .begin_turn(&thread.id, &prior, "Existing transcript", false)
            .unwrap();
        engine.recorder(&plan).finish_if_needed();
        let old_scope = prior.provider_scope();
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(gpui_kit::size(px(1200.), px(780.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine.clone(), data.path().into(), w, cx));
            owner = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let owner = owner.unwrap();
        cx.update_window(frame.into(), |_, win, app| {
            assert!(win.try_find("connect-provider").is_some());
            assert!(win.try_find("agent-picker").is_none());
            win.click("connect-provider", app);
            owner.update(app, |workspace, cx| {
                assert!(workspace.panel == Panel::Settings);
                workspace.open_thread(&thread.id, win, cx);
                for c in &mut workspace.providers.all {
                    c.available = true;
                }
                workspace.provider_auth_changed("codex", Some(&b.id), Some(&SIGNED), cx);
                assert_eq!(workspace.bound_scope.as_deref(), Some(old_scope.as_str()));
                assert!(workspace.agents.get(workspace.agent_ix).is_none());
                assert!(
                    workspace
                        .open
                        .as_ref()
                        .unwrap()
                        .items
                        .iter()
                        .any(|i| i.text == "Existing transcript")
                );
                assert!(!workspace.start_turn("Not sent".to_string(), vec![], win, cx));
                assert_eq!(engine.store().list_runs(&thread.id).unwrap().len(), 1);
                workspace.provider_auth_changed("codex", Some(&a.id), Some(&SIGNED), cx);
                assert_eq!(
                    workspace.agents[workspace.agent_ix].account_id(),
                    Some(a.id.as_str())
                );
                workspace.provider_auth_changed("codex", Some(&a.id), None, cx);
                assert!(workspace.agents.get(workspace.agent_ix).is_none());
                let ix = workspace
                    .agents
                    .iter()
                    .position(|c| c.account_id() == Some(&b.id))
                    .unwrap();
                workspace.select_agent(ix, cx);
                assert_eq!(
                    workspace.agents[workspace.agent_ix].account_id(),
                    Some(b.id.as_str())
                );
            });
        })
        .unwrap();
    }
}
