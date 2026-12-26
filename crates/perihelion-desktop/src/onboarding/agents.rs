//! The Agents section of the Welcome page: what each agent still needs,
//! installing it, signing in and "Add to PATH". The order and words follow
//! T3 Code; signing in is the code of Settings → Providers.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use perihelion_acp::Cancel;
use perihelion_acp::provider_release::{UpdateCommand, UpdateFailure, Vendor};
use perihelion_engine::CliPath;

use super::*;
use crate::settings_view::{WelcomeAgent, WelcomeState};

/// Runs a vendor's installer; tests put a fake in its place.
pub(super) type Installer =
    dyn Fn(&UpdateCommand, &Cancel, &dyn Fn(String)) -> Result<(), UpdateFailure> + Send + Sync;

/// Always listed first, in T3 Code's order.
const FIRST: [&str; 3] = ["claude-code", "codex", "antigravity"];

#[derive(Default)]
pub(super) struct Setup {
    /// The one agent whose steps are open.
    pub(super) open: Option<String>,
    queue: VecDeque<String>,
    running: Option<(String, Arc<Cancel>)>,
    /// The last line the running installer printed.
    line: String,
    failed: HashMap<String, String>,
    /// Agents whose sign-in this opening of their row already started, so a
    /// cancelled or failed one does not start again by itself.
    pub(super) begun: HashSet<String>,
    show_command: bool,
    other_ways: bool,
    show_more: bool,
    confirm_all: bool,
    /// Walking through "Set up all".
    all: bool,
    pub(super) path: Option<CliPath>,
    pub(super) path_error: Option<SharedString>,
    path_result: Option<SharedString>,
}

fn rank(state: WelcomeState) -> u8 {
    match state {
        WelcomeState::Ready | WelcomeState::Installed => 0,
        WelcomeState::SignedOut => 1,
        WelcomeState::Off | WelcomeState::NeedsNode => 2,
        WelcomeState::Checking => 3,
        WelcomeState::NotInstalled => 4,
    }
}

/// Claude Code, Codex and Antigravity, then the other agents found here; the
/// second list is what "Add more agents" hides.
pub(super) fn arrange(agents: Vec<WelcomeAgent>) -> (Vec<WelcomeAgent>, Vec<WelcomeAgent>) {
    let first = |agent: &WelcomeAgent| FIRST.iter().position(|id| *id == agent.id);
    let (mut main, mut more): (Vec<_>, Vec<_>) = agents.into_iter().partition(|agent| {
        first(agent).is_some()
            || !matches!(
                agent.state,
                WelcomeState::NotInstalled | WelcomeState::Checking
            )
    });
    main.sort_by_cached_key(|agent| {
        let place = first(agent).unwrap_or(FIRST.len());
        let state = if place < FIRST.len() {
            0
        } else {
            rank(agent.state)
        };
        (place, state, agent.label.clone())
    });
    more.sort_by_cached_key(|agent| agent.label.clone());
    (main, more)
}

/// What "Set up all" acts on: every agent that needs an install Perihelion can run,
/// or a sign-in.
pub(super) fn to_set_up(main: &[WelcomeAgent]) -> Vec<&WelcomeAgent> {
    main.iter()
        .filter(|agent| match agent.state {
            WelcomeState::SignedOut => true,
            WelcomeState::NotInstalled => Vendor::installer(&agent.id).is_some(),
            _ => false,
        })
        .collect()
}

impl OnboardingView {
    /// Whether installs, "Set up all", a sign-in or an import are still on the page, or
    /// an install failed: leaving it then keeps it for the next opening.
    pub(crate) fn has_work(&self) -> bool {
        let setup = &self.setup;
        setup.running.is_some()
            || !setup.queue.is_empty()
            || !setup.failed.is_empty()
            || setup.all
            || setup
                .open
                .as_ref()
                .is_some_and(|id| setup.begun.contains(id))
            || self.importing()
    }

    /// Catches a kept page up with what changed while it was away.
    pub(crate) fn reopened(&mut self, cx: &mut Context<Self>) {
        self.settings = self.engine.settings().unwrap_or_default();
        self.agents = self.engine.agents();
        self.notice = None;
        self.status = None;
        self.with_panel(cx, |panel, cx| panel.welcome_recheck(cx));
        cx.notify();
    }

    pub(super) fn welcome_agents(&self, cx: &App) -> Vec<WelcomeAgent> {
        #[cfg(test)]
        if self.panel.is_none() {
            return self.test_agents.clone();
        }
        self.panel
            .as_ref()
            .map_or_else(Vec::new, |(panel, _)| panel.read(cx).welcome_agents())
    }

    fn with_panel(
        &mut self,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut SettingsView, &mut Context<SettingsView>),
    ) {
        if let Some((panel, _)) = &self.panel {
            panel.update(cx, act);
        }
    }

    pub(super) fn open_row(&mut self, id: &str, cx: &mut Context<Self>) {
        self.setup.open = Some(id.to_owned());
        self.setup.begun.remove(id);
        self.setup.show_command = false;
        self.setup.other_ways = false;
        cx.notify();
    }

    fn close_row(&mut self, id: &str, cx: &mut Context<Self>) {
        self.setup.open = None;
        self.setup.all = false;
        self.cancel_install(id);
        let id = id.to_owned();
        self.with_panel(cx, |panel, cx| panel.welcome_cancel_sign_in(&id, cx));
        cx.notify();
    }

    /// Starts the sign-in of the open agent once it is installed and signed out,
    /// as T3 Code does: installing leads on to signing in with no further press.
    pub(super) fn begin_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.setup.open.clone() else {
            return;
        };
        let signed_out = self
            .welcome_agents(cx)
            .iter()
            .any(|a| a.id == id && a.state == WelcomeState::SignedOut);
        if !signed_out || !self.setup.begun.insert(id.clone()) {
            return;
        }
        if let Some((panel, _)) = &self.panel {
            panel.update(cx, |panel, cx| panel.welcome_sign_in(&id, window, cx));
        }
    }

    /// The page is no longer on screen, so no sign-in follows by itself:
    /// nobody would see it, or be there to cancel it. One under way goes on.
    pub(crate) fn left(&mut self) {
        self.setup.all = false;
        if let Some(open) = &self.setup.open
            && !self.setup.begun.contains(open)
        {
            self.setup.open = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn test_open_row(&self) -> Option<&str> {
        self.setup.open.as_deref()
    }

    /// Closes the row of an agent that became ready and, during "Set up all",
    /// opens the next one.
    pub(super) fn advance(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.setup.open.clone() else {
            return;
        };
        let (main, _) = arrange(self.welcome_agents(cx));
        if !main
            .iter()
            .any(|a| a.id == open && a.state == WelcomeState::Ready)
        {
            return;
        }
        self.setup.open = None;
        if self.setup.all {
            match to_set_up(&main).first() {
                Some(next) => {
                    let next = next.id.clone();
                    self.open_row(&next, cx);
                }
                None => self.setup.all = false,
            }
        }
        cx.notify();
    }

    fn set_up_all(&mut self, cx: &mut Context<Self>) {
        let (main, _) = arrange(self.welcome_agents(cx));
        let todo: Vec<(String, bool)> = to_set_up(&main)
            .iter()
            .map(|a| (a.id.clone(), a.state == WelcomeState::NotInstalled))
            .collect();
        self.setup.confirm_all = false;
        self.setup.all = true;
        if let Some((first, _)) = todo.first() {
            self.open_row(&first.clone(), cx);
        }
        for (id, install) in todo {
            if install {
                self.queue_install(&id, cx);
            }
        }
    }

    /// Installs run one after another.
    pub(super) fn queue_install(&mut self, id: &str, cx: &mut Context<Self>) {
        let running = self.setup.running.as_ref().is_some_and(|(r, _)| r == id);
        if running || self.setup.queue.iter().any(|q| q == id) {
            return;
        }
        self.setup.failed.remove(id);
        self.setup.queue.push_back(id.to_owned());
        self.start_next_install(cx);
    }

    fn start_next_install(&mut self, cx: &mut Context<Self>) {
        if self.setup.running.is_some() {
            return;
        }
        let Some(id) = self.setup.queue.pop_front() else {
            return;
        };
        let Some(vendor) = Vendor::installer(&id) else {
            return;
        };
        let cancel = Arc::new(Cancel::default());
        self.setup.running = Some((id.clone(), cancel.clone()));
        // On the app, not on this page: quitting ends it even when the page is gone.
        let quit = cancel.clone();
        App::on_app_quit(cx, move |_| {
            quit.cancel_now();
            std::future::ready(())
        })
        .detach();
        self.setup.line.clear();
        let install = self.computer.install.clone();
        let (said, lines) = async_channel::unbounded();
        let stop = cancel.clone();
        let job = cx.background_spawn(async move {
            install(&vendor.install_command(), &stop, &|line| {
                let _ = said.try_send(line);
            })
        });
        cx.spawn(async move |this, cx| {
            while let Ok(line) = lines.recv().await {
                let _ = this.update(cx, |this, cx| {
                    this.setup.line = line;
                    cx.notify();
                });
            }
            let outcome = job.await;
            let _ = this.update(cx, |this, cx| {
                this.setup.running = None;
                match outcome {
                    Ok(()) => this.with_panel(cx, |panel, cx| panel.welcome_recheck(cx)),
                    Err(_) if cancel.cancelled() => {}
                    Err(failure) => {
                        let tail: Vec<&str> = failure.output.lines().rev().take(4).collect();
                        let mut said = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
                        if said.is_empty() {
                            said = failure.message;
                        }
                        this.setup.failed.insert(id, said);
                    }
                }
                this.start_next_install(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn cancel_install(&mut self, id: &str) {
        self.setup.queue.retain(|queued| queued != id);
        if let Some((running, cancel)) = &self.setup.running
            && running == id
        {
            cancel.cancel();
        }
    }

    fn add_to_path(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.setup.path.clone() else {
            return;
        };
        self.setup.path_error = None;
        let file = plan.file();
        let job = cx.background_spawn(async move { plan.apply() });
        cx.spawn(async move |this, cx| {
            let outcome = job.await;
            let _ = this.update(cx, |this, cx| {
                match outcome {
                    Ok(()) => {
                        this.setup.path = None;
                        let added = file.unwrap_or_else(|| "~/.local/bin".to_owned());
                        this.setup.path_result = Some(
                            format!("Added to {added}. Open a new terminal to use `perihelion`.")
                                .into(),
                        );
                    }
                    Err(error) => {
                        this.setup.path_error =
                            Some(format!("Could not add perihelion: {error}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_agents(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let agents = self.welcome_agents(cx);
        if agents.is_empty() {
            return muted(look, "Checking your agents…").into_any_element();
        }
        let (main, more) = arrange(agents);
        let todo = to_set_up(&main);
        let tools = h_flex()
            .justify_end()
            .gap_2()
            .child(
                Button::new("welcome-refresh")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .label("Check again")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.with_panel(cx, |panel, cx| panel.welcome_recheck(cx))
                    })),
            )
            .when(todo.len() > 1 && !self.setup.confirm_all, |d| {
                d.child(
                    Button::new("welcome-set-up-all")
                        .primary()
                        .small()
                        .label("Set up all")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.setup.confirm_all = true;
                            cx.notify();
                        })),
                )
            });
        let confirm = self.setup.confirm_all.then(|| {
            let steps = todo.iter().map(|agent| {
                let install = (agent.state == WelcomeState::NotInstalled)
                    .then(|| Vendor::installer(&agent.id))
                    .flatten();
                muted(
                    look,
                    match install {
                        Some(vendor) => format!(
                            "Install {} with `{}`, then you sign in",
                            agent.label,
                            vendor.install_script()
                        ),
                        None => format!("Sign in to {}", agent.label),
                    },
                )
            });
            v_flex()
                .p_3()
                .gap_2()
                .rounded(look.radius)
                .border_1()
                .border_color(look.accent)
                .child(div().text_sm().font_medium().child("Set up all will:"))
                .children(steps)
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("welcome-set-up-all-confirm")
                                .primary()
                                .small()
                                .label("Set up all")
                                .on_click(cx.listener(|this, _, _, cx| this.set_up_all(cx))),
                        )
                        .child(
                            Button::new("welcome-set-up-all-cancel")
                                .ghost()
                                .small()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.setup.confirm_all = false;
                                    cx.notify();
                                })),
                        ),
                )
        });
        let next = todo.first().map(|a| a.id.clone());
        let rows: Vec<AnyElement> = main
            .iter()
            .map(|agent| self.agent_row(agent, next.as_ref() == Some(&agent.id), look, cx))
            .collect();
        let show_more = self.setup.show_more;
        let more_rows: Vec<AnyElement> = more
            .iter()
            .filter(|_| show_more)
            .map(|agent| self.agent_row(agent, false, look, cx))
            .collect();
        v_flex()
            .gap_2()
            .child(tools)
            .children(confirm)
            .child(card(look, rows))
            .when(!more.is_empty(), |d| {
                d.child(
                    h_flex().child(
                        Button::new("welcome-more")
                            .ghost()
                            .small()
                            .aria_expanded(show_more)
                            .icon(chevron(show_more))
                            .label("Add more agents")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.setup.show_more = !this.setup.show_more;
                                cx.notify();
                            })),
                    ),
                )
            })
            .when(!more_rows.is_empty(), |d| d.child(card(look, more_rows)))
            .children(self.path_row(look, cx))
            .into_any_element()
    }

    fn agent_row(
        &self,
        agent: &WelcomeAgent,
        next: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.setup.open.as_ref() == Some(&agent.id) {
            return self.open_agent(agent, look, cx);
        }
        let installing = self
            .setup
            .running
            .as_ref()
            .is_some_and(|(r, _)| *r == agent.id);
        let queued = self.setup.queue.contains(&agent.id);
        let detail = if installing {
            "Installing…"
        } else if queued {
            "Up next"
        } else {
            match agent.state {
                WelcomeState::Checking => "Checking…",
                WelcomeState::NotInstalled => "Not set up",
                WelcomeState::NeedsNode => "Installed · needs Node.js",
                WelcomeState::Off => "Turned off",
                WelcomeState::SignedOut => "Installed · not signed in",
                WelcomeState::Installed => "Installed",
                WelcomeState::Ready => "",
            }
        };
        let label = match agent.state {
            WelcomeState::NotInstalled => Some("Set up"),
            WelcomeState::Off => Some("Turn on"),
            WelcomeState::SignedOut => Some("Sign in"),
            WelcomeState::Installed | WelcomeState::NeedsNode => Some("Details"),
            WelcomeState::Checking | WelcomeState::Ready => None,
        };
        let state = agent.state;
        let id = agent.id.clone();
        let button = label.map(|label| {
            Button::new(SharedString::from(format!("welcome-agent-{id}")))
                .small()
                .map(|button| {
                    if next && self.setup.open.is_none() {
                        button.primary()
                    } else {
                        button.outline()
                    }
                })
                .label(label)
                .accessibility_label(format!("{label}: {}", agent.label))
                .on_click(cx.listener(move |this, _, window, cx| match state {
                    WelcomeState::Off => {
                        let id = id.clone();
                        this.with_panel(cx, |panel, cx| panel.welcome_turn_on(&id, cx));
                    }
                    WelcomeState::SignedOut => {
                        this.open_row(&id, cx);
                        this.begin_sign_in(window, cx);
                    }
                    _ => this.open_row(&id, cx),
                }))
        });
        h_flex()
            .px_3()
            .py_2p5()
            .gap_3()
            .items_center()
            .child(crate::workspace::provider_mark(
                &agent.id,
                20.,
                look.secondary,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_medium().child(agent.label.clone()))
                    .when(!detail.is_empty(), |d| d.child(muted(look, detail))),
            )
            .when(agent.state == WelcomeState::Ready, |d| {
                d.child(badge("Ready", look.added, look.added_surface))
            })
            .children(button)
            .into_any_element()
    }

    fn open_agent(&self, agent: &WelcomeAgent, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let id = agent.id.clone();
        let name = agent.label.clone();
        let vendor = Vendor::installer(&id);
        let installed = agent.state != WelcomeState::NotInstalled;
        let step = if installed { 2 } else { 1 };
        let bars = h_flex().gap_1().children((1..=2).map(|n| {
            div().w(px(28.)).h(px(3.)).rounded_full().bg(if n <= step {
                look.accent
            } else {
                look.inset
            })
        }));
        let cancel_id = id.clone();
        let header = h_flex()
            .gap_3()
            .items_center()
            .child(crate::workspace::provider_mark(&id, 20., look.secondary))
            .child(div().flex_1().text_sm().font_medium().child(name.clone()))
            .child(muted(look, format!("Step {step} of 2")))
            .child(bars)
            .child(
                Button::new(SharedString::from(format!("welcome-cancel-{id}")))
                    .ghost()
                    .small()
                    .label("Cancel")
                    .on_click(cx.listener(move |this, _, _, cx| this.close_row(&cancel_id, cx))),
            );
        let install = match vendor {
            _ if installed => muted(look, "1. Installed").into_any_element(),
            Some(vendor) => self.install_step(&id, &name, vendor, look, cx),
            None => muted(
                look,
                format!("Perihelion cannot install {name}. Follow its own instructions, then press Check again."),
            )
            .into_any_element(),
        };
        let sign_in = installed.then(|| self.sign_in_step(agent, look, cx));
        let other_ways = self.setup.other_ways;
        let row = self
            .panel
            .as_ref()
            .filter(|_| other_ways)
            .and_then(|(panel, _)| {
                let id = id.clone();
                panel.update(cx, |panel, cx| panel.welcome_agent_row(&id, cx))
            });
        v_flex()
            .p_3()
            .gap_3()
            .child(header)
            .child(install)
            .children(sign_in)
            .child(
                h_flex().child(
                    Button::new(SharedString::from(format!("welcome-other-{id}")))
                        .ghost()
                        .xsmall()
                        .aria_expanded(other_ways)
                        .icon(chevron(other_ways))
                        .label("Other ways to sign in")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.setup.other_ways = !this.setup.other_ways;
                            cx.notify();
                        })),
                ),
            )
            .children(row)
            .into_any_element()
    }

    fn install_step(
        &self,
        id: &str,
        name: &str,
        vendor: Vendor,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let running = self.setup.running.as_ref().is_some_and(|(r, _)| r == id);
        let queued = self.setup.queue.iter().any(|q| q == id);
        let failed = self.setup.failed.get(id);
        let show = self.setup.show_command;
        let install_id = id.to_owned();
        v_flex()
            .gap_2()
            .child(div().text_sm().child(format!("1. Install {name}")))
            .when(running, |d| {
                let line = self.setup.line.clone();
                d.child(muted(look, "Starting the official installer…"))
                    .when(!line.is_empty(), |d| d.child(muted(look, line).truncate()))
            })
            .when(queued, |d| d.child(muted(look, "Up next")))
            .when_some(failed, |d, said| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(look.error)
                        .child("Could not install."),
                )
                .child(muted(look, said.clone()))
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!("welcome-install-{id}")))
                            .primary()
                            .small()
                            .label(if failed.is_some() { "Retry" } else { "Install" })
                            .disabled(running || queued)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.queue_install(&install_id, cx)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("welcome-command-{id}")))
                            .ghost()
                            .small()
                            .aria_expanded(show)
                            .label(if show { "Hide command" } else { "Show command" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.setup.show_command = !this.setup.show_command;
                                cx.notify();
                            })),
                    ),
            )
            .when(show, |d| {
                d.child(
                    div()
                        .p_2()
                        .rounded(px(6.))
                        .bg(look.inset)
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(vendor.install_script()),
                )
            })
            .into_any_element()
    }

    fn sign_in_step(
        &self,
        agent: &WelcomeAgent,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = &agent.label;
        match agent.state {
            WelcomeState::NeedsNode => {
                return muted(
                    look,
                    format!("{name} is installed. Its adapter also needs Node.js (npx): install it, then press Check again."),
                )
                .into_any_element();
            }
            WelcomeState::Installed => {
                return muted(
                    look,
                    format!(
                        "Perihelion cannot check the sign-in of {name}. Sign in with its own CLI."
                    ),
                )
                .into_any_element();
            }
            _ => {}
        }
        let id = agent.id.clone();
        let (card, message) = self.panel.as_ref().map_or((None, None), |(panel, _)| {
            panel.update(cx, |panel, cx| {
                let card = panel
                    .welcome_sign_in_card(cx)
                    .filter(|(provider, _)| *provider == id)
                    .map(|(_, card)| card);
                (card, panel.welcome_message())
            })
        });
        let signing_in = card.is_some();
        let sign_in_id = agent.id.clone();
        v_flex()
            .gap_2()
            .child(div().text_sm().child(format!("2. Sign in to {name}")))
            .children(message.map(|message| muted(look, message)))
            .children(card)
            .when(!signing_in, |d| {
                d.child(
                    h_flex().child(
                        Button::new(SharedString::from(format!("welcome-signin-{}", agent.id)))
                            .primary()
                            .small()
                            .label("Sign in")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some((panel, _)) = &this.panel {
                                    panel.update(cx, |panel, cx| {
                                        panel.welcome_sign_in(&sign_in_id, window, cx)
                                    });
                                }
                            })),
                    ),
                )
            })
            .into_any_element()
    }

    fn path_row(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(result) = &self.setup.path_result {
            return Some(muted(look, result.clone()).into_any_element());
        }
        let plan = self.setup.path.as_ref()?;
        let adds = match plan.file() {
            Some(file) => format!("Adds one line to {file}."),
            None => "Adds a link in ~/.local/bin.".to_owned(),
        };
        let row = h_flex()
            .gap_3()
            .items_center()
            .child(
                muted(look, format!("Use perihelion from any terminal. {adds}"))
                    .flex_1()
                    .min_w_0(),
            )
            .child(
                Button::new("welcome-path")
                    .outline()
                    .small()
                    .label("Add to PATH")
                    .on_click(cx.listener(|this, _, _, cx| this.add_to_path(cx))),
            );
        let error = self
            .setup
            .path_error
            .clone()
            .map(|error| div().text_xs().text_color(look.error).child(error));
        Some(
            v_flex()
                .gap_1()
                .child(row)
                .children(error)
                .into_any_element(),
        )
    }
}
