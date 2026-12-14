//! Providers tab: ACP agents, sign-in terminal, binary overrides, custom providers.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempa_acp::{
    AgentPreset, AuthMode, AuthStatus, CliCommand, Profile, login_command, logout, logout_command,
    resolve_program,
};
use tempa_engine::{AgentChoice, CustomProviderConfig, ProviderOverride};

use super::{
    AuthProbe, AuthTerminal, Look, SettingsEvent, SettingsView, card, clear_input, read_text,
    section, slugify,
};
use crate::terminal_view::{TerminalExited, TerminalView};

/// Auth shortcuts shown as a quick row: `(button label, command line)`.
const QUICK_AUTH: [(&str, &str); 2] = [
    ("gh auth login", "gh auth login"),
    ("glab auth login", "glab auth login"),
];

/// How long a status probe may run before it reports "unknown".
const STATUS_TIMEOUT: Duration = Duration::from_secs(15);

/// The user's default account: the only one managed from this tab.
const DEFAULT_ACCOUNT: Profile<'static> = Profile {
    dir: None,
    mode: AuthMode::OfficialCli,
};

/// The program to resolve for `preset`'s vendor CLI. A binary override replaces
/// it, except for adapter presets (`npx`): the override then replaces the
/// adapter, not the CLI.
fn cli_program<'a>(preset: &'a AgentPreset, binary_override: Option<&'a str>) -> &'a str {
    match binary_override {
        Some(binary) if preset.launch.program != "npx" => binary,
        _ => &preset.cli,
    }
}

/// Resolves the CLI and asks it for the account status. Blocks: run it off
/// the UI thread.
fn probe(preset: &AgentPreset, binary_override: Option<&str>) -> AuthProbe {
    let cli = resolve_program(cli_program(preset, binary_override));
    let status = match &cli {
        Some(cli) => tempa_acp::status(&preset.id, cli, &DEFAULT_ACCOUNT, STATUS_TIMEOUT),
        None => AuthStatus::Unknown {
            reason: "the CLI is not installed".to_owned(),
        },
    };
    AuthProbe { cli, status }
}

/// The badge text of an installed provider.
fn status_label(status: &AuthStatus) -> String {
    match status {
        AuthStatus::SignedIn { detail: Some(d) } => format!("Signed in · {d}"),
        AuthStatus::SignedIn { detail: None } => "Signed in".to_owned(),
        AuthStatus::SignedOut => "Signed out".to_owned(),
        AuthStatus::Unknown { .. } => "Status unknown".to_owned(),
    }
}

fn command_line(program: &Path, args: &[String]) -> String {
    let name = program
        .file_name()
        .map_or_else(|| program.to_string_lossy(), |n| n.to_string_lossy());
    std::iter::once(name.into_owned())
        .chain(args.iter().cloned())
        .collect::<Vec<_>>()
        .join(" ")
}

impl SettingsView {
    fn add_custom_provider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label = read_text(&self.new_label, cx);
        let program = read_text(&self.new_program, cx);
        if label.is_empty() || program.is_empty() {
            self.notice = Some("Enter both a provider name and a binary command.".into());
            cx.notify();
            return;
        }
        let args: Vec<String> = read_text(&self.new_args, cx)
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let model = read_text(&self.new_model, cx);
        let default_model = if model.is_empty() {
            "default".to_owned()
        } else {
            model
        };
        let id = format!("custom-{}", slugify(&label));
        let provider = CustomProviderConfig {
            id,
            label,
            program,
            args,
            env: Vec::new(),
            default_model,
            enabled: true,
        };
        match self.engine.upsert_custom_provider(provider) {
            Ok(()) => {
                self.custom_providers = self.engine.custom_providers().unwrap_or_default();
                self.refresh_agents();
                for input in [
                    self.new_label.clone(),
                    self.new_program.clone(),
                    self.new_args.clone(),
                    self.new_model.clone(),
                ] {
                    clear_input(&input, window, cx);
                }
                self.notice = None;
                cx.emit(SettingsEvent::ProvidersChanged);
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't save provider: {error}").into());
            }
        }
        cx.notify();
    }

    fn remove_custom_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        match self.engine.remove_custom_provider(id) {
            Ok(()) => {
                self.custom_providers = self.engine.custom_providers().unwrap_or_default();
                self.refresh_agents();
                self.notice = None;
                cx.emit(SettingsEvent::ProvidersChanged);
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't remove provider: {error}").into());
            }
        }
        cx.notify();
    }

    /// Picks the provider to override and loads its saved override into the form.
    fn select_override_provider(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self
            .settings
            .provider_overrides
            .iter()
            .find(|o| o.provider_id == id)
            .cloned();
        let path = existing
            .as_ref()
            .and_then(|o| o.binary_path.clone())
            .unwrap_or_default();
        let args = existing.map(|o| o.extra_args.join(" ")).unwrap_or_default();
        self.override_provider = Some(id.to_owned());
        self.override_path
            .update(cx, |s, cx| s.set_value(path, window, cx));
        self.override_args
            .update(cx, |s, cx| s.set_value(args, window, cx));
        cx.notify();
    }

    /// Saves the override form for the selected provider; `reset` removes it.
    fn save_override(&mut self, reset: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.override_provider.clone() else {
            self.notice = Some("Select a provider first.".into());
            cx.notify();
            return;
        };
        let path = read_text(&self.override_path, cx);
        let extra_args: Vec<String> = read_text(&self.override_args, cx)
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        self.settings
            .provider_overrides
            .retain(|o| o.provider_id != id);
        if reset {
            clear_input(&self.override_path.clone(), window, cx);
            clear_input(&self.override_args.clone(), window, cx);
        } else if !path.is_empty() || !extra_args.is_empty() {
            self.settings.provider_overrides.push(ProviderOverride {
                provider_id: id,
                binary_path: (!path.is_empty()).then_some(path),
                extra_args,
            });
        }
        self.save_settings(cx);
        self.refresh_agents();
        self.probe_all_auth(cx);
        cx.emit(SettingsEvent::ProvidersChanged);
    }

    fn terminal_cwd(&self) -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.engine.data_dir().to_path_buf())
    }

    /// The saved binary override of provider `id`, if any.
    fn binary_override(&self, id: &str) -> Option<String> {
        self.settings
            .provider_overrides
            .iter()
            .find(|o| o.provider_id == id)
            .and_then(|o| o.binary_path.as_deref())
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
    }

    /// Re-reads every built-in provider's account status off the UI thread.
    pub(super) fn probe_all_auth(&mut self, cx: &mut Context<Self>) {
        for preset in tempa_acp::presets() {
            self.probe_auth(&preset.id, cx);
        }
    }

    /// Re-reads one built-in provider's account status off the UI thread.
    fn probe_auth(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(preset) = tempa_acp::presets().into_iter().find(|p| p.id == id) else {
            return;
        };
        let binary = self.binary_override(id);
        let id = id.to_owned();
        let key = id.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { probe(&preset, binary.as_deref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.auth.insert(id, result);
                cx.notify();
            });
        });
        self.auth_tasks.insert(key, task);
        cx.notify();
    }

    /// Opens (or replaces) the inline terminal on the vendor CLI `command`,
    /// run directly without a shell. The provider is re-probed when it exits.
    fn open_cli_terminal(
        &mut self,
        provider: &str,
        command: CliCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = command_line(&command.program, &command.args);
        let program = command.program.to_string_lossy().into_owned();
        let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        let cwd = self.terminal_cwd();
        let view = cx.new(|cx| {
            TerminalView::with_command_env(
                cwd,
                &program,
                &args,
                command.env,
                command.env_remove,
                window,
                cx,
            )
        });
        let provider = provider.to_owned();
        let exited = cx.subscribe(&view, move |this, _, _: &TerminalExited, cx| {
            this.probe_auth(&provider, cx)
        });
        window.focus(&view.read(cx).focus_handle(), cx);
        self.auth_terminal = Some(AuthTerminal {
            title: title.into(),
            view,
            _exited: Some(exited),
        });
        cx.notify();
    }

    /// Opens (or replaces) the inline shell terminal and types `command` into it.
    fn open_shell_terminal(
        &mut self,
        command: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self.terminal_cwd();
        let view = cx.new(|cx| TerminalView::new(cwd, window, cx));
        view.update(cx, |terminal, _| {
            terminal.send_text(&format!("{command}\n"))
        });
        window.focus(&view.read(cx).focus_handle(), cx);
        self.auth_terminal = Some(AuthTerminal {
            title: command.into(),
            view,
            _exited: None,
        });
        cx.notify();
    }

    /// Signs provider `id` out through its CLI (off the UI thread). A CLI that
    /// needs interaction runs in the auth terminal instead.
    fn sign_out(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_signout = None;
        let Some(cli) = self.auth.get(id).and_then(|p| p.cli.clone()) else {
            self.notice = Some("Couldn't sign out: the CLI was not found. Check again.".into());
            cx.notify();
            return;
        };
        let id = id.to_owned();
        let key = id.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let (job_id, job_cli) = (id.clone(), cli.clone());
            let result = cx
                .background_spawn(async move { logout(&job_id, &job_cli, &DEFAULT_ACCOUNT) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        this.status = Some("Signed out.".into());
                        this.notice = None;
                        this.probe_auth(&id, cx);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
                        match logout_command(&id, &cli, &DEFAULT_ACCOUNT) {
                            Some(command) => this.open_cli_terminal(&id, command, window, cx),
                            None => this.notice = Some("This provider has no sign-out.".into()),
                        }
                    }
                    Err(e) => this.notice = Some(format!("Couldn't sign out: {e}").into()),
                }
                cx.notify();
            });
        });
        self.signout_tasks.insert(key, task);
        cx.notify();
    }

    pub(super) fn render_providers_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let mono = look.mono.clone();
        let muted = look.muted;

        let agent_rows =
            self.agents
                .iter()
                .map(|agent| {
                    let cmd = if agent.launch.args.is_empty() {
                        agent.launch.program.clone()
                    } else {
                        format!("{} {}", agent.launch.program, agent.launch.args.join(" "))
                    };
                    let probe = self.auth.get(&agent.id);
                    let (badge, color) = if agent.offline {
                        ("Offline demo".to_owned(), look.muted)
                    } else if !agent.available || probe.is_some_and(|p| p.cli.is_none()) {
                        ("Not found".to_owned(), look.faint)
                    } else if let Some(probe) = probe {
                        let color = if matches!(probe.status, AuthStatus::SignedIn { .. }) {
                            look.added
                        } else {
                            look.muted
                        };
                        (status_label(&probe.status), color)
                    } else if self.auth_tasks.contains_key(&agent.id) {
                        ("Checking…".to_owned(), look.muted)
                    } else {
                        ("Installed".to_owned(), look.added)
                    };
                    let cli = probe.and_then(|p| p.cli.as_deref());
                    let login = cli.and_then(|cli| login_command(&agent.id, cli, &DEFAULT_ACCOUNT));
                    let can_logout = cli.is_some_and(|cli| {
                        logout_command(&agent.id, cli, &DEFAULT_ACCOUNT).is_some()
                    });
                    let confirming = self.confirm_signout.as_deref() == Some(agent.id.as_str());
                    let button = |action: &str| {
                        Button::new(SharedString::from(format!("{action}-{}", agent.id)))
                            .outline()
                            .small()
                    };
                    h_flex()
                        .px_3()
                        .py_2()
                        .gap_3()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(div().text_sm().font_medium().child(agent.label.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(mono.clone())
                                        .text_color(muted)
                                        .truncate()
                                        .child(cmd),
                                ),
                        )
                        .child(div().text_xs().text_color(color).child(badge))
                        .when_some(login, |row, command| {
                            let id = agent.id.clone();
                            row.child(button("signin").label("Sign in").on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.open_cli_terminal(&id, command.clone(), window, cx)
                                },
                            )))
                        })
                        .when(can_logout && !confirming, |row| {
                            let id = agent.id.clone();
                            row.child(button("signout").label("Sign out").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.confirm_signout = Some(id.clone());
                                    cx.notify();
                                },
                            )))
                        })
                        .when(can_logout && confirming, |row| {
                            let id = agent.id.clone();
                            row.child(
                                button("signout-confirm")
                                    .danger()
                                    .label("Confirm sign out")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.sign_out(&id, window, cx)
                                    })),
                            )
                            .child(
                                button("signout-cancel")
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm_signout = None;
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(probe.is_some() && !agent.offline, |row| {
                            let id = agent.id.clone();
                            row.child(button("check").label("Check").on_click(
                                cx.listener(move |this, _, _, cx| this.probe_auth(&id, cx)),
                            ))
                        })
                        .items_center()
                        .into_any_element()
                })
                .collect();

        let quick_auth = h_flex()
            .gap_2()
            .items_center()
            .child(div().text_xs().text_color(muted).child("Quick sign-in:"))
            .children(QUICK_AUTH.iter().map(|&(label, command)| {
                Button::new(SharedString::from(format!("quick-{label}")))
                    .outline()
                    .small()
                    .label(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_shell_terminal(command.to_owned(), window, cx)
                    }))
            }));
        let auth_panel = self.auth_terminal.as_ref().map(|auth| {
            let (command, terminal) = (&auth.title, &auth.view);
            v_flex()
                .rounded(look.radius)
                .border_1()
                .border_color(look.border)
                .overflow_hidden()
                .child(
                    h_flex()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .bg(look.surface)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_family(mono.clone())
                                .child(format!("$ {command}")),
                        )
                        .child(
                            Button::new("auth-terminal-close")
                                .ghost()
                                .small()
                                .label("×")
                                .accessibility_label("Close terminal")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.auth_terminal = None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().h(px(220.)).w_full().child(terminal.clone()))
        });

        // Built-in providers are the non-offline agents that are not custom.
        let builtin: Vec<&AgentChoice> = self
            .agents
            .iter()
            .filter(|a| !a.offline && !self.custom_providers.iter().any(|c| c.id == a.id))
            .collect();

        let override_form = v_flex()
            .p_3()
            .gap_2()
            .rounded(look.radius)
            .border_1()
            .border_color(look.border)
            .bg(look.surface)
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Pick a provider, then set the binary to run and any extra arguments."),
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .children(builtin.iter().map(|agent| {
                        let id = agent.id.clone();
                        let selected = self.override_provider.as_deref() == Some(id.as_str());
                        let has_override = self
                            .settings
                            .provider_overrides
                            .iter()
                            .any(|o| o.provider_id == id);
                        let label = if has_override {
                            format!("{} •", agent.label)
                        } else {
                            agent.label.clone()
                        };
                        Button::new(SharedString::from(format!("ovr-{id}")))
                            .small()
                            .label(label)
                            .when(selected, |b| b.primary())
                            .when(!selected, |b| b.outline())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_override_provider(&id, window, cx)
                            }))
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.override_path)))
                    .child(div().flex_1().child(Input::new(&self.override_args))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("override-save")
                            .primary()
                            .small()
                            .label("Save override")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_override(false, window, cx)
                            })),
                    )
                    .child(
                        Button::new("override-reset")
                            .outline()
                            .small()
                            .label("Reset")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_override(true, window, cx)
                            })),
                    ),
            );

        let custom_rows: Vec<AnyElement> = self
            .custom_providers
            .iter()
            .map(|provider| {
                let id = provider.id.clone();
                let cmd = format!("{} {}", provider.program, provider.args.join(" "));
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(provider.label.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(muted)
                                    .truncate()
                                    .child(cmd),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("rm-custom-{id}")))
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remove_custom_provider(&id, cx)
                            })),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex()
            .gap_4()
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .font_medium()
                                    .child("Available Agents (ACP)"),
                            )
                            .child(
                                Button::new("providers-refresh")
                                    .outline()
                                    .small()
                                    .label("Refresh")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_agents();
                                        this.probe_all_auth(cx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(card(&look, agent_rows)),
            )
            .child(section(
                "Interactive Auth Terminal",
                v_flex()
                    .gap_2()
                    .child(quick_auth)
                    .children(auth_panel)
                    .into_any_element(),
            ))
            .child(section(
                "Binary Path Override",
                override_form.into_any_element(),
            ))
            .when(!custom_rows.is_empty(), |this| {
                this.child(section("Custom ACP Providers", card(&look, custom_rows)))
            })
            .child(section(
                "Add Custom ACP Provider",
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded(look.radius)
                    .border_1()
                    .border_color(look.border)
                    .bg(look.surface)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.new_label)))
                            .child(div().flex_1().child(Input::new(&self.new_program))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.new_args)))
                            .child(div().w(px(180.)).child(Input::new(&self.new_model)))
                            .child(
                                Button::new("add-custom-provider")
                                    .primary()
                                    .label("Add")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_custom_provider(window, cx)
                                    })),
                            ),
                    )
                    .into_any_element(),
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset(id: &str) -> AgentPreset {
        tempa_acp::presets()
            .into_iter()
            .find(|p| p.id == id)
            .expect("preset exists")
    }

    #[test]
    fn override_replaces_the_cli_unless_the_preset_runs_through_npx() {
        let agy = preset("antigravity");
        assert_eq!(cli_program(&agy, None), "agy");
        assert_eq!(cli_program(&agy, Some("/opt/agy")), "/opt/agy");
        let claude = preset("claude-code");
        assert_eq!(claude.launch.program, "npx");
        assert_eq!(cli_program(&claude, Some("/opt/adapter")), "claude");
    }

    #[test]
    fn badges_follow_the_status() {
        let signed_in = AuthStatus::SignedIn {
            detail: Some("a@b.c".to_owned()),
        };
        assert_eq!(status_label(&signed_in), "Signed in · a@b.c");
        assert_eq!(
            status_label(&AuthStatus::SignedIn { detail: None }),
            "Signed in"
        );
        assert_eq!(status_label(&AuthStatus::SignedOut), "Signed out");
        let unknown = AuthStatus::Unknown {
            reason: String::new(),
        };
        assert_eq!(status_label(&unknown), "Status unknown");
    }

    #[test]
    fn terminal_title_drops_the_cli_directory() {
        let args = ["auth".to_owned(), "login".to_owned()];
        assert_eq!(
            command_line(Path::new("/usr/local/bin/claude"), &args),
            "claude auth login"
        );
    }
}
