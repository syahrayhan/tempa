//! Providers tab, ACP Registry section: browse the agents published on the
//! open ACP Registry, add one (it then sits beside the built-in agents),
//! update or remove it, and sign in through the methods the agent itself
//! advertises over ACP (its own browser flow, or a terminal login).

use crate::motion::Button;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Sizable as _, StyledExt as _, button::ButtonVariants as _, h_flex,
    input::Input, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, Window, div, prelude::FluentBuilder as _,
};

use perihelion_acp::AuthMethod;
use perihelion_engine::{
    AGENT_SIGN_IN_TIMEOUT, AgentChoice, RegistryEntry, RegistryListing, safe_auth_env,
};

use super::{Look, SettingsView, card, read_text};
use crate::terminal_view::{TerminalExited, TerminalView};
use crate::theme;

/// The registry is read again when the kept copy is older than this.
const STALE_AFTER_MS: i64 = 24 * 60 * 60 * 1000;

/// Where the sign-in of one registry agent stands.
#[derive(Clone, Debug)]
pub(super) enum SignIn {
    /// Starting the agent to read its sign-in methods.
    Loading,
    /// The methods the agent advertised.
    Methods(Vec<AuthMethod>),
    /// Waiting for the agent's own sign-in flow (method name).
    Waiting(String),
    Done(String),
    Failed(String),
}

/// What the ACP Registry section keeps between frames.
#[derive(Default)]
pub(super) struct RegistryState {
    pub(super) listing: Option<RegistryListing>,
    pub(super) entries: Vec<RegistryEntry>,
    pub(super) loading: bool,
    pub(super) error: Option<SharedString>,
    /// Agent ids being added, updated or removed.
    pub(super) busy: std::collections::HashSet<String>,
    /// Sign-in state per provider id.
    pub(super) sign_in: std::collections::HashMap<String, SignIn>,
}

/// Whether `entry` matches the search text (name, id, description, authors).
pub(super) fn matches(entry: &RegistryEntry, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let agent = &entry.agent;
    [
        agent.name.as_str(),
        agent.id.as_str(),
        agent.description.as_str(),
    ]
    .iter()
    .any(|field| field.to_lowercase().contains(&query))
        || agent
            .authors
            .iter()
            .any(|a| a.to_lowercase().contains(&query))
}

/// Added agents first (updates before the rest), then by name.
fn order(entries: &mut [&RegistryEntry]) {
    entries.sort_by_key(|e| {
        (
            e.installed_version.is_none(),
            !e.has_update(),
            e.agent.name.to_lowercase(),
        )
    });
}

/// "2 hours ago" style age of a timestamp.
fn age(fetched_at: i64, now: i64) -> String {
    let minutes = (now - fetched_at).max(0) / 60_000;
    match minutes {
        0 => "just now".to_owned(),
        1 => "1 minute ago".to_owned(),
        m if m < 60 => format!("{m} minutes ago"),
        m if m < 120 => "1 hour ago".to_owned(),
        m if m < 24 * 60 => format!("{} hours ago", m / 60),
        m if m < 48 * 60 => "yesterday".to_owned(),
        m => format!("{} days ago", m / (24 * 60)),
    }
}

/// The command a terminal sign-in method runs.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct TerminalSignIn {
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    /// Environment entries left out because they could change which programs
    /// run or which servers are trusted.
    dropped: Vec<String>,
}

/// The terminal command and environment of a terminal sign-in method: the
/// agent's own launch with the method's arguments appended. Environment
/// entries that would change program lookup or trust are dropped.
pub(super) fn terminal_sign_in(
    choice: &AgentChoice,
    method: &AuthMethod,
) -> Option<TerminalSignIn> {
    let terminal = method.terminal.as_ref()?;
    let mut args = choice.launch.args.clone();
    args.extend(terminal.args.iter().cloned());
    let mut env = choice.launch.env.clone();
    let mut dropped = Vec::new();
    for (key, value) in &terminal.env {
        if safe_auth_env(key) {
            env.retain(|(k, _)| k != key);
            env.push((key.clone(), value.clone()));
        } else {
            dropped.push(key.clone());
        }
    }
    Some(TerminalSignIn {
        program: choice.launch.program.clone(),
        args,
        env,
        dropped,
    })
}

impl SettingsView {
    /// Loads the kept copy of the registry, and reads it again when that copy
    /// is missing or a day old.
    pub(super) fn open_registry(&mut self, cx: &mut Context<Self>) {
        if self.registry.listing.is_none() {
            self.registry.listing = self.engine.cached_acp_registry();
            self.rebuild_registry_entries();
        }
        let stale = self
            .registry
            .listing
            .as_ref()
            .is_none_or(|l| perihelion_core::now_ms() - l.fetched_at > STALE_AFTER_MS);
        if stale && !self.registry.loading && self.registry.error.is_none() {
            self.refresh_registry(cx);
        }
    }

    fn rebuild_registry_entries(&mut self) {
        self.registry.entries = match &self.registry.listing {
            Some(listing) => self.engine.registry_entries(&listing.registry),
            None => Vec::new(),
        };
    }

    /// Reads the registry off the UI thread.
    pub(super) fn refresh_registry(&mut self, cx: &mut Context<Self>) {
        if self.registry.loading {
            return;
        }
        self.registry.loading = true;
        self.registry.error = None;
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.acp_registry() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.registry.loading = false;
                match result {
                    Ok(listing) => {
                        this.registry.error = listing
                            .stale_reason
                            .as_ref()
                            .map(|r| format!("Showing the last copy: {r}").into());
                        this.registry.listing = Some(listing);
                        this.rebuild_registry_entries();
                    }
                    Err(error) => {
                        this.registry.error =
                            Some(format!("Couldn't read the ACP Registry: {error}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Adds or updates registry agent `agent_id` off the UI thread (an
    /// archive may need downloading).
    fn install_registry_agent(&mut self, agent_id: &str, cx: &mut Context<Self>) {
        let Some(entry) = self
            .registry
            .entries
            .iter()
            .find(|e| e.agent.id == agent_id)
        else {
            return;
        };
        if !self.registry.busy.insert(agent_id.to_owned()) {
            return;
        }
        let agent = entry.agent.clone();
        let updating = entry.installed_version.is_some();
        let engine = self.engine.clone();
        let id = agent_id.to_owned();
        self.status = None;
        cx.spawn(async move |this, cx| {
            let name = agent.name.clone();
            let result = cx
                .background_spawn(async move { engine.install_registry_agent(&agent) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.registry.busy.remove(&id);
                match result {
                    Ok(provider) => {
                        this.notice = None;
                        let verb = if updating { "Updated" } else { "Added" };
                        this.status = Some(
                            format!("{verb} {name}. Pick it from the agent menu in any thread.")
                                .into(),
                        );
                        this.registry.sign_in.remove(&provider.id);
                        this.after_registry_change(cx);
                    }
                    Err(error) => {
                        this.notice = Some(format!("Couldn't add {name}: {error}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn remove_registry_agent(&mut self, provider_id: &str, cx: &mut Context<Self>) {
        self.remove_provider(
            provider_id,
            perihelion_engine::Engine::remove_registry_agent,
            "Couldn't remove the agent",
            |this, id, cx| {
                this.status = None;
                this.registry.sign_in.remove(id);
                this.after_registry_change(cx);
            },
            cx,
        );
    }

    fn after_registry_change(&mut self, cx: &mut Context<Self>) {
        self.custom_providers = self.engine.custom_providers().unwrap_or_default();
        self.refresh_agents();
        self.rebuild_registry_entries();
        cx.emit(super::SettingsEvent::ProvidersChanged);
    }

    /// Starts the agent to list its sign-in methods.
    fn load_sign_in_methods(&mut self, provider_id: &str, cx: &mut Context<Self>) {
        let Some(choice) = self.agents.iter().find(|a| a.id == provider_id).cloned() else {
            return;
        };
        let id = provider_id.to_owned();
        self.registry.sign_in.insert(id.clone(), SignIn::Loading);
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.agent_sign_in_methods(&choice) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let state = match result {
                    Ok(methods) => SignIn::Methods(methods),
                    Err(error) => SignIn::Failed(format!("Couldn't start the agent: {error}")),
                };
                this.registry.sign_in.insert(id, state);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Runs sign-in method `method` of provider `provider_id`: in the auth
    /// terminal for a terminal method, through `authenticate` otherwise.
    fn run_sign_in(
        &mut self,
        provider_id: &str,
        method: AuthMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(choice) = self.agents.iter().find(|a| a.id == provider_id).cloned() else {
            return;
        };
        let id = provider_id.to_owned();
        if let Some(TerminalSignIn {
            program,
            args,
            env,
            dropped,
        }) = terminal_sign_in(&choice, &method)
        {
            if self.auth_running(cx) {
                self.notice = Some("Finish or cancel the current sign-in first.".into());
                cx.notify();
                return;
            }
            let title = std::iter::once(program.clone())
                .chain(args.iter().cloned())
                .collect::<Vec<_>>()
                .join(" ");
            let cwd = self.terminal_cwd();
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let view = cx.new(|cx| {
                TerminalView::with_command_env(
                    cwd,
                    &program,
                    &arg_refs,
                    env,
                    Vec::new(),
                    window,
                    cx,
                )
            });
            let failed = view.read(cx).start_error().cloned();
            let exit_id = id.clone();
            let exited = cx.subscribe(&view, move |this, source, event: &TerminalExited, cx| {
                let Some(active) = this.auth_terminal.as_ref() else {
                    return;
                };
                if active.view != source {
                    return;
                }
                let cancelled = active.cancelling;
                this.end_sign_in_status();
                if cancelled {
                    this.auth_terminal = None;
                    this.show_auth_terminal = false;
                    this.registry.sign_in.insert(
                        exit_id.clone(),
                        SignIn::Failed("The sign-in was cancelled.".to_owned()),
                    );
                    cx.notify();
                    return;
                }
                let state = match event.0 {
                    Some(0) => SignIn::Done("Signed in from the terminal.".to_owned()),
                    Some(code) => SignIn::Failed(format!("The sign-in ended with code {code}.")),
                    None => SignIn::Failed("The sign-in was stopped.".to_owned()),
                };
                this.registry.sign_in.insert(exit_id.clone(), state);
                cx.notify();
            });
            let observed = cx.observe(&view, |_, _, cx| cx.notify());
            self.show_auth_terminal = false;
            self.page.reveal_sign_in();
            self.auth_terminal_target = None;
            self.auth_terminal = Some(super::AuthTerminal {
                label: method.name.clone().into(),
                title: title.into(),
                view,
                _exited: Some(exited),
                _observed: observed,
                exit_error: None,
                cancelling: false,
                _profile_use: None,
            });
            let note = if dropped.is_empty() {
                format!("Finish {} in the sign-in terminal.", method.name)
            } else {
                format!(
                    "Finish {} in the sign-in terminal. Left out for safety: {}.",
                    method.name,
                    dropped.join(", ")
                )
            };
            // A program that never started sends no exit event.
            let state = match failed {
                Some(reason) => {
                    self.auth_terminal = None;
                    SignIn::Failed(format!("Could not start {program}: {reason}"))
                }
                None => SignIn::Waiting(note),
            };
            self.registry.sign_in.insert(id, state);
            cx.notify();
            return;
        }
        self.registry
            .sign_in
            .insert(id.clone(), SignIn::Waiting(method.name.clone()));
        let engine = self.engine.clone();
        let method_id = method.id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    engine.sign_in_agent(&choice, &method_id, AGENT_SIGN_IN_TIMEOUT)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let state = match result {
                    Ok(()) => SignIn::Done(format!("Signed in with {}.", method.name)),
                    Err(error) => SignIn::Failed(error.to_string()),
                };
                this.registry.sign_in.insert(id, state);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The ACP Registry section of the Providers tab.
    pub(super) fn render_registry_section(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = look.muted;
        let query = read_text(&self.registry_search, cx);
        let mut visible: Vec<&RegistryEntry> = self
            .registry
            .entries
            .iter()
            .filter(|e| matches(e, &query))
            .collect();
        order(&mut visible);
        let added = self
            .registry
            .entries
            .iter()
            .filter(|e| e.installed_version.is_some())
            .count();
        let summary = match &self.registry.listing {
            Some(listing) => format!(
                "{} agents · {} added · read {}",
                self.registry.entries.len(),
                added,
                age(listing.fetched_at, perihelion_core::now_ms())
            ),
            None if self.registry.loading => "Reading the registry…".to_owned(),
            None => "Not read yet".to_owned(),
        };

        let header = h_flex()
            .gap_2()
            .flex_wrap()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(muted)
                    .child("Agents published on the open ACP Registry. Add one and it shows up next to the built-in agents."),
            )
            .child(div().text_xs().text_color(muted).child(summary))
            .child(
                Button::new("registry-refresh")
                    .outline()
                    .small()
                    .label(if self.registry.loading {
                        "Reading…"
                    } else {
                        "Refresh"
                    })
                    .disabled(self.registry.loading)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.registry.error = None;
                        this.refresh_registry(cx);
                    })),
            );

        let rows: Vec<AnyElement> = visible
            .iter()
            .map(|entry| self.render_registry_row(entry, look, cx))
            .collect();
        let empty = if self.registry.entries.is_empty() {
            None
        } else if rows.is_empty() {
            Some(format!("No agent matches “{query}”."))
        } else {
            None
        };

        v_flex()
            .gap_3()
            .child(header)
            .when_some(self.registry.error.clone(), |this, error| {
                this.child(div().text_xs().text_color(muted).child(error))
            })
            .when(!self.registry.entries.is_empty(), |this| {
                this.child(
                    Input::new(&self.registry_search)
                        .px_3()
                        .h(theme::layout::input_h()),
                )
            })
            .when_some(empty, |this, text| {
                this.child(div().text_xs().text_color(muted).child(text))
            })
            .when(!rows.is_empty(), |this| this.child(card(look, rows)))
            .into_any_element()
    }

    pub(super) fn render_registry_row(
        &self,
        entry: &RegistryEntry,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = look.muted;
        let agent = &entry.agent;
        let id = agent.id.clone();
        let provider_id = perihelion_engine::registry_provider_id(&agent.id);
        let busy = self.registry.busy.contains(&agent.id);
        let button = |action: &str| {
            Button::new(SharedString::from(format!("reg-{action}-{}", agent.id)))
                .outline()
                .small()
        };
        let (badge, color) = if let Some(preset) = entry.built_in {
            (format!("Built in ({preset})"), look.muted)
        } else if entry.has_update() {
            (
                format!(
                    "v{} → v{}",
                    entry.installed_version.as_deref().unwrap_or_default(),
                    agent.version
                ),
                look.added,
            )
        } else if let Some(version) = &entry.installed_version {
            (format!("Added · v{version}"), look.added)
        } else if entry.method.is_none() {
            ("Not for this computer".to_owned(), look.faint)
        } else {
            (format!("v{}", agent.version), look.muted)
        };
        let mut meta: Vec<String> = Vec::new();
        if let Some(method) = entry.method {
            meta.push(method.label().to_owned());
        }
        if !agent.authors.is_empty() {
            meta.push(agent.authors.join(", "));
        }
        if let Some(license) = &agent.license {
            meta.push(license.clone());
        }
        if let Some(link) = agent.website.as_ref().or(agent.repository.as_ref()) {
            meta.push(link.clone());
        }
        let runtime_note = entry
            .missing_runtime
            .filter(|_| entry.built_in.is_none())
            .map(|runtime| match runtime {
                "npx" => "Needs Node.js (npx) on this computer.".to_owned(),
                "uvx" => "Needs uv (uvx) on this computer.".to_owned(),
                other => format!("Needs {other} on this computer."),
            });
        let installed = entry.installed_version.is_some();
        let can_add = entry.built_in.is_none() && entry.method.is_some() && !installed;

        let header = h_flex()
            .px_3()
            .py_2()
            .gap_3()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().text_sm().font_medium().child(agent.name.clone()))
                    .when(!agent.description.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(agent.description.clone()),
                        )
                    })
                    .when(!meta.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(look.faint)
                                .truncate()
                                .child(meta.join(" · ")),
                        )
                    })
                    .when_some(runtime_note, |this, note| {
                        this.child(div().text_xs().text_color(muted).child(note))
                    }),
            )
            .child(div().text_xs().text_color(color).child(badge))
            .when(busy, |row| {
                row.child(button("busy").label("Working…").disabled(true))
            })
            .when(!busy && can_add, |row| {
                let id = id.clone();
                row.child(button("add").primary().label("Add").on_click(
                    cx.listener(move |this, _, _, cx| this.install_registry_agent(&id, cx)),
                ))
            })
            .when(!busy && installed && entry.has_update(), |row| {
                let id = id.clone();
                row.child(button("update").primary().label("Update").on_click(
                    cx.listener(move |this, _, _, cx| this.install_registry_agent(&id, cx)),
                ))
            })
            .when(!busy && installed, |row| {
                let sign_in_id = provider_id.clone();
                let remove_id = provider_id.clone();
                row.child(button("signin").label("Sign in").on_click(
                    cx.listener(move |this, _, _, cx| this.load_sign_in_methods(&sign_in_id, cx)),
                ))
                .child(
                    Button::new(SharedString::from(format!("reg-rm-{}", agent.id)))
                        .ghost()
                        .small()
                        .icon(IconName::Trash)
                        .accessibility_label("Remove agent")
                        .disabled(self.removing.contains(&remove_id))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_registry_agent(&remove_id, cx)
                        })),
                )
            });

        let sign_in = self.registry.sign_in.get(&provider_id).cloned();
        v_flex()
            .child(header)
            .when_some(sign_in, |this, state| {
                this.child(self.render_sign_in(&provider_id, state, look, cx))
            })
            .into_any_element()
    }

    fn render_sign_in(
        &self,
        provider_id: &str,
        state: SignIn,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = look.muted;
        let row = h_flex()
            .px_3()
            .pb_2()
            .pl_6()
            .gap_2()
            .items_center()
            .flex_wrap();
        match state {
            SignIn::Loading => row
                .child(div().text_xs().text_color(muted).child("Starting the agent…"))
                .into_any_element(),
            SignIn::Methods(methods) if methods.is_empty() => row
                .child(div().text_xs().text_color(muted).child(
                    "This agent lists no sign-in method. It may need none, or read a key from its environment.",
                ))
                .into_any_element(),
            SignIn::Methods(methods) => row
                .child(div().text_xs().text_color(muted).child("Sign in with:"))
                .children(methods.into_iter().enumerate().map(|(ix, method)| {
                    let id = provider_id.to_owned();
                    let label = if method.terminal.is_some() {
                        format!("{} (terminal)", method.name)
                    } else {
                        method.name.clone()
                    };
                    let tooltip = method.description.clone().unwrap_or_default();
                    Button::new(SharedString::from(format!("reg-auth-{provider_id}-{ix}")))
                        .outline()
                        .small()
                        .label(label)
                        .when(!tooltip.is_empty(), |b| b.tooltip(tooltip))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run_sign_in(&id, method.clone(), window, cx)
                        }))
                }))
                .into_any_element(),
            SignIn::Waiting(what) => row
                .child(div().text_xs().text_color(muted).child(format!(
                    "Waiting for {what}. Finish the sign-in the agent opened (up to {} minutes).",
                    AGENT_SIGN_IN_TIMEOUT.as_secs() / 60
                )))
                .into_any_element(),
            SignIn::Done(text) => row
                .child(div().text_xs().text_color(look.added).child(text))
                .into_any_element(),
            SignIn::Failed(text) => {
                let id = provider_id.to_owned();
                row.child(div().text_xs().text_color(muted).child(text))
                    .child(
                        Button::new(SharedString::from(format!("reg-auth-retry-{provider_id}")))
                            .ghost()
                            .small()
                            .label("Try again")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.load_sign_in_methods(&id, cx)
                            })),
                    )
                    .into_any_element()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_acp::{AgentLaunch, TerminalAuth};
    use perihelion_engine::RegistryAgent;

    fn entry(name: &str, installed: Option<&str>, version: &str) -> RegistryEntry {
        RegistryEntry {
            agent: RegistryAgent {
                id: name.to_lowercase(),
                name: name.to_owned(),
                version: version.to_owned(),
                description: format!("{name} does things"),
                authors: vec!["Acme".to_owned()],
                ..RegistryAgent::default()
            },
            method: None,
            missing_runtime: None,
            installed_version: installed.map(str::to_owned),
            built_in: None,
        }
    }

    #[test]
    fn search_looks_at_name_description_and_authors() {
        let amp = entry("Amp", None, "1");
        assert!(matches(&amp, ""));
        assert!(matches(&amp, "AMP"));
        assert!(matches(&amp, "does things"));
        assert!(matches(&amp, "acme"));
        assert!(!matches(&amp, "goose"));
    }

    #[test]
    fn added_agents_and_updates_come_first() {
        let a = entry("Alpha", None, "1");
        let b = entry("Beta", Some("1"), "1");
        let c = entry("Gamma", Some("1"), "2");
        let mut list = vec![&a, &b, &c];
        order(&mut list);
        let names: Vec<_> = list.iter().map(|e| e.agent.name.as_str()).collect();
        assert_eq!(names, ["Gamma", "Beta", "Alpha"]);
    }

    #[test]
    fn ages_read_naturally() {
        let hour = 60 * 60 * 1000;
        assert_eq!(age(0, 0), "just now");
        assert_eq!(age(0, 5 * 60_000), "5 minutes ago");
        assert_eq!(age(0, 3 * hour), "3 hours ago");
        assert_eq!(age(0, 30 * hour), "yesterday");
        assert_eq!(age(0, 72 * hour), "3 days ago");
    }

    #[gpui_kit::test]
    fn a_sign_in_that_cannot_start_does_not_wait(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = perihelion_engine::Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let missing = data.path().join("missing").to_string_lossy().into_owned();
        let window =
            cx.add_window(|window, cx| SettingsView::new_unprobed(engine, None, window, cx));
        window
            .update(cx, |this, window, cx| {
                this.agents.push(choice(&missing));
                let method = AuthMethod {
                    id: "login".into(),
                    name: "Log in".into(),
                    description: None,
                    terminal: Some(TerminalAuth {
                        args: Vec::new(),
                        env: Vec::new(),
                    }),
                };
                this.run_sign_in("registry-x", method, window, cx);
                assert!(matches!(
                    this.registry.sign_in.get("registry-x"),
                    Some(SignIn::Failed(_))
                ));
                assert!(this.auth_terminal.is_none());
                assert!(!this.unfinished(cx));
            })
            .unwrap();
    }

    fn choice(program: &str) -> AgentChoice {
        AgentChoice {
            id: "registry-x".into(),
            label: "X".into(),
            provider: "registry-x".into(),
            model: "default".into(),
            launch: AgentLaunch {
                name: "X".into(),
                program: program.into(),
                args: vec!["--acp".into()],
                env: vec![("MODE".into(), "acp".into())],
                env_remove: Vec::new(),
            },
            available: true,
            offline: false,
            models: Vec::new(),
            options: Vec::new(),
            account: None,
            needs_account: false,
            enabled: true,
        }
    }

    #[test]
    fn terminal_sign_in_reuses_the_launch_and_drops_unsafe_env() {
        let choice = choice("/data/registry/x/1/x");
        let method = AuthMethod {
            id: "login".into(),
            name: "Log in".into(),
            description: None,
            terminal: Some(TerminalAuth {
                args: vec!["--login".into()],
                env: vec![
                    ("MODE".into(), "login".into()),
                    ("DYLD_INSERT_LIBRARIES".into(), "/tmp/x".into()),
                ],
            }),
        };
        let run = terminal_sign_in(&choice, &method).unwrap();
        assert_eq!(run.program, "/data/registry/x/1/x");
        assert_eq!(run.args, ["--acp", "--login"]);
        assert_eq!(run.env, [("MODE".to_owned(), "login".to_owned())]);
        assert_eq!(run.dropped, ["DYLD_INSERT_LIBRARIES"]);
        let agent_method = AuthMethod {
            terminal: None,
            ..method
        };
        assert!(terminal_sign_in(&choice, &agent_method).is_none());
    }
}
