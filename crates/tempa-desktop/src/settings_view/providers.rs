//! Providers tab: ACP agents, Tempa accounts, sign-in terminal, binary
//! overrides, custom providers.
//!
//! Claude Code and Antigravity run only on Tempa's own accounts: each one is a
//! private config home that the vendor CLI signs in to from Tempa's terminal.
//! The terminal account the user already has is never shown, used or signed
//! out here. Other providers keep using the default (terminal) account.

use crate::motion::Button;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
    button::ButtonVariants as _, h_flex, input::Input, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempa_acp::{
    AgentPreset, AntigravityLoginAttempt, AuthMode, AuthStatus, CliCommand, CliLoginMethod,
    Profile, login_command, login_command_with_method, logout, logout_command, resolve_program,
};
use tempa_engine::{
    AgentChoice, CustomProviderConfig, ProviderAccount, ProviderOverride, is_managed_provider,
    supports_accounts,
};

use super::{
    AuthProbe, AuthTerminal, Group, Look, Sections, SettingsEvent, SettingsView, card, clear_input,
    disclosure, labeled_field, read_text, section_with_action, slugify,
};
use crate::terminal_view::{TerminalExited, TerminalView};
use crate::theme;

/// Auth shortcuts shown as a quick row: `(button label, command line)`.
const QUICK_AUTH: [(&str, &str); 2] = [
    ("gh auth login", "gh auth login"),
    ("glab auth login", "glab auth login"),
];

fn owns_named_disconnect(provider: &str) -> bool {
    matches!(provider, "antigravity" | "claude-code" | "codex")
}

const CODEX_SETUP_URL: &str = "https://developers.openai.com/codex/cli/";
const CLAUDE_SETUP_URL: &str = "https://code.claude.com/docs/en/setup";
const AGY_SETUP_URL: &str =
    "https://antigravity.google/docs/getting-started/?app=antigravity&tab=cli";

/// Keep ChatGPT sign-in discoverable even before Codex is on the GUI's PATH.
fn collapse_provider(sign_in_only: bool, id: &str, offline: bool, unavailable: bool) -> bool {
    !sign_in_only && (offline || (unavailable && id != "codex"))
}

/// How long a status probe may run before it reports "unknown".
const STATUS_TIMEOUT: Duration = Duration::from_secs(15);

/// What a status probe, sign-in or sign-out acts on: a provider's default
/// account, or one of Tempa's own accounts with its config home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AuthTarget {
    pub(super) provider: String,
    pub(super) account: Option<ProviderAccount>,
    dir: Option<PathBuf>,
}

impl AuthTarget {
    pub(super) fn key(&self) -> String {
        auth_key(&self.provider, self.account.as_ref().map(|a| a.id.as_str()))
    }

    fn profile(&self) -> Profile<'_> {
        Profile {
            dir: self.dir.as_deref(),
            mode: AuthMode::OfficialCli,
        }
    }
}

/// Key of [`SettingsView::auth`] and friends: the provider id for its default
/// account, `provider/account` for a Tempa account.
fn auth_key(provider: &str, account: Option<&str>) -> String {
    match account {
        Some(id) => format!("{provider}/{id}"),
        None => provider.to_owned(),
    }
}

/// The program to resolve for `preset`'s vendor CLI. A binary override replaces
/// it, except for adapter presets (`npx`): the override then replaces the
/// adapter, not the CLI.
fn cli_program<'a>(preset: &'a AgentPreset, binary_override: Option<&'a str>) -> &'a str {
    match binary_override {
        Some(binary) if preset.launch.program != "npx" => binary,
        _ => &preset.cli,
    }
}

/// Resolves the CLI and asks it for the status of `target`'s account. Blocks:
/// run it off the UI thread.
fn probe(preset: &AgentPreset, binary_override: Option<&str>, target: &AuthTarget) -> AuthProbe {
    let cli = resolve_program(cli_program(preset, binary_override));
    let status = match &cli {
        None if preset.id == "antigravity" && target.dir.is_some() => tempa_acp::status(
            &preset.id,
            Path::new("agy"),
            &target.profile(),
            STATUS_TIMEOUT,
        ),
        Some(cli) => tempa_acp::status(&preset.id, cli, &target.profile(), STATUS_TIMEOUT),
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

fn is_signed_in(status: Option<&AuthStatus>) -> bool {
    matches!(status, Some(AuthStatus::SignedIn { .. }))
}

fn can_show_sign_out(
    can_logout: bool,
    status: Option<&AuthStatus>,
    is_probing: bool,
    is_signing_out: bool,
) -> bool {
    can_logout && is_signed_in(status) && !is_probing && !is_signing_out
}

fn can_show_sign_in(provider_id: &str, status: Option<&AuthStatus>, is_signing_out: bool) -> bool {
    !is_signing_out && (!is_signed_in(status) || provider_id == "opencode")
}

fn sign_in_button_label(provider_id: &str, status: Option<&AuthStatus>) -> &'static str {
    if provider_id == "opencode" && is_signed_in(status) {
        "Add login"
    } else {
        "Sign in"
    }
}

fn remove_confirm_label(status: Option<&AuthStatus>) -> &'static str {
    if is_signed_in(status) {
        "Sign out and remove"
    } else {
        "Remove"
    }
}

/// Extracts a connected email address from a signed-in status detail, e.g.
/// `"me@x.dev"` or `"me@x.dev (Google OAuth)"`.
fn extract_email(status: &AuthStatus) -> Option<String> {
    let AuthStatus::SignedIn {
        detail: Some(detail),
    } = status
    else {
        return None;
    };
    detail
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '<' | '>' | '(' | ')'))
        .find_map(|token| {
            let token = token.trim_matches(|c: char| matches!(c, '.' | ':' | '"' | '\''));
            let (local, domain) = token.split_once('@')?;
            if !local.is_empty()
                && !domain.is_empty()
                && !domain.contains('@')
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
            {
                Some(token.to_owned())
            } else {
                None
            }
        })
}

/// True when `label` is an auto-generated placeholder (`Account 1`, `Account 2`, …).
fn is_default_account_label(label: &str) -> bool {
    label
        .trim()
        .strip_prefix("Account ")
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// Extracts an OAuth device-flow code (e.g. `ABCD-1234` or `WXYZ-5678`) from
/// CLI terminal output, if present.
fn extract_device_code(text: &str) -> Option<String> {
    text.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '"' | '\'')
    })
    .find_map(|token| {
        let token = token.trim_matches(|c: char| matches!(c, '.' | ':'));
        let (left, right) = token.split_once('-')?;
        if left.len() == 4
            && right.len() == 4
            && left
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            && right
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            && token.chars().any(|c| c.is_ascii_uppercase())
            && token.chars().any(|c| c.is_ascii_digit())
        {
            Some(token.to_owned())
        } else {
            None
        }
    })
}

/// Whether a multi-account provider can add another account right now.
/// Always allowed as long as the vendor CLI is installed.
fn can_show_add_account(cli_available: bool) -> bool {
    cli_available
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
            registry: None,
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
                self.show_add_custom_provider = false;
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
                self.show_add_custom_provider = false;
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

    pub(super) fn terminal_cwd(&self) -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.engine.data_dir().to_path_buf())
    }

    /// The saved binary override of provider `id`, if any.
    pub(super) fn binary_override(&self, id: &str) -> Option<String> {
        self.settings
            .provider_overrides
            .iter()
            .find(|o| o.provider_id == id)
            .and_then(|o| o.binary_path.as_deref())
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
    }

    /// Re-reads every built-in provider's account status off the UI thread:
    /// each Tempa account of a managed provider, the default account of the
    /// others.
    pub(super) fn probe_all_auth(&mut self, cx: &mut Context<Self>) {
        for preset in tempa_acp::presets() {
            self.probe_provider(&preset.id, cx);
        }
    }

    /// Re-reads the account status of every account of provider `id`.
    fn probe_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        if is_managed_provider(id) {
            // Also resolves the CLI, which "Add account" needs before any
            // account exists.
            self.probe_target(self.cli_target(id), cx);
        } else {
            self.probe_target(self.default_target(id), cx);
        }
        if supports_accounts(id) {
            for account in self.accounts.get(id).cloned().unwrap_or_default() {
                if let Some(target) = self.account_target(&account) {
                    self.probe_target(target, cx);
                }
            }
        }
    }

    /// The default account of provider `id`. Never used for managed providers.
    fn default_target(&self, id: &str) -> AuthTarget {
        AuthTarget {
            provider: id.to_owned(),
            account: None,
            dir: None,
        }
    }

    /// For a managed provider only the CLI lookup of this target is used: its
    /// status is never probed, so the terminal account isn't even asked.
    fn cli_target(&self, id: &str) -> AuthTarget {
        self.default_target(id)
    }

    /// A Tempa account with its config home, `None` when the path is invalid.
    fn account_target(&self, account: &ProviderAccount) -> Option<AuthTarget> {
        let dir = self.engine.provider_account_dir(account).ok()?;
        Some(AuthTarget {
            provider: account.provider_id.clone(),
            account: Some(account.clone()),
            dir: Some(dir),
        })
    }

    /// Re-reads one account's status off the UI thread. For the CLI target of
    /// a managed provider only the CLI is resolved.
    fn probe_target(&mut self, target: AuthTarget, cx: &mut Context<Self>) {
        let Some(preset) = tempa_acp::presets()
            .into_iter()
            .find(|p| p.id == target.provider)
        else {
            return;
        };
        let binary = self.binary_override(&target.provider);
        let key = target.key();
        let override_blocker = target.account.as_ref().and_then(|_| {
            self.named_profile_blocker(
                &target.provider,
                self.known_cli(&target.provider).as_deref(),
            )
            .filter(|reason| *reason != tempa_acp::ISOLATION_UNAVAILABLE)
        });
        if self.signing_out.contains(&key) {
            return;
        }
        self.usage.close_if(&key);
        let insert_key = key.clone();
        self.probing.insert(key.clone());
        let cli_only = target.account.is_none() && is_managed_provider(&target.provider);
        let probed_account = target.account.clone();
        let provider = target.provider.clone();
        let probe_engine = self.engine.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if cli_only {
                        Some(AuthProbe {
                            cli: resolve_program(cli_program(&preset, binary.as_deref())),
                            status: AuthStatus::Unknown {
                                reason: "the terminal account is not used".to_owned(),
                            },
                        })
                    } else {
                        let _lease = if let Some(account) = &target.account {
                            Some(
                                probe_engine
                                    .use_provider_profile(&account.provider_id, &account.id)
                                    .ok()?,
                            )
                        } else {
                            None
                        };
                        if let Some(reason) = override_blocker {
                            Some(AuthProbe {
                                cli: resolve_program(cli_program(&preset, binary.as_deref())),
                                status: AuthStatus::Unknown {
                                    reason: reason.into(),
                                },
                            })
                        } else {
                            Some(probe(&preset, binary.as_deref(), &target))
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.probing.remove(&insert_key);
                this.auth_tasks.remove(&insert_key);
                let Some(result) = result else {
                    cx.notify();
                    return;
                };
                if this.signing_out.contains(&insert_key)
                    || probed_account.as_ref().is_some_and(|account| {
                        !this
                            .engine
                            .provider_accounts(&account.provider_id)
                            .is_ok_and(|profiles| profiles.iter().any(|p| p.id == account.id))
                    })
                {
                    cx.notify();
                    return;
                }
                if !cli_only {
                    cx.emit(SettingsEvent::ProviderAuthChanged {
                        provider,
                        account_id: probed_account.as_ref().map(|a| a.id.clone()),
                        status: Some(result.status.clone()),
                    });
                }
                if let Some(account) = probed_account.as_ref()
                    && is_managed_provider(&account.provider_id)
                    && is_signed_in(Some(&result.status))
                    && this
                        .engine
                        .activate_provider_account_if_unset(&account.provider_id, &account.id)
                        .unwrap_or(false)
                {
                    this.refresh_agents();
                    cx.emit(SettingsEvent::ProvidersChanged);
                }
                if let Some(account) = probed_account.as_ref()
                    && !owns_named_disconnect(&account.provider_id)
                    && let Some(email) = extract_email(&result.status)
                {
                    let current_label = this
                        .accounts
                        .get(&account.provider_id)
                        .and_then(|list| list.iter().find(|a| a.id == account.id))
                        .map(|a| a.label.as_str())
                        .unwrap_or(account.label.as_str());
                    if is_default_account_label(current_label)
                        && current_label != email
                        && this
                            .engine
                            .rename_provider_account(&account.provider_id, &account.id, &email)
                            .is_ok()
                    {
                        this.refresh_agents();
                        cx.emit(SettingsEvent::ProvidersChanged);
                    }
                }
                this.auth.insert(insert_key.clone(), result);
                this.maybe_check_release(&insert_key, cx);
                cx.notify();
            });
        });
        self.auth_tasks.insert(key, task);
        cx.notify();
    }

    /// The vendor CLI of provider `id`, once a probe has found it.
    fn known_cli(&self, id: &str) -> Option<PathBuf> {
        self.auth.get(id).and_then(|p| p.cli.clone())
    }

    pub(super) fn auth_terminal_running(&self, cx: &Context<Self>) -> bool {
        self.auth_terminal
            .as_ref()
            .is_some_and(|auth| auth.view.read(cx).is_alive())
    }

    fn named_profile_blocker(&self, provider: &str, cli: Option<&Path>) -> Option<&'static str> {
        if !owns_named_disconnect(provider) {
            return None;
        }
        if self.settings.provider_overrides.iter().any(|over| {
            over.provider_id == provider
                && (over
                    .binary_path
                    .as_ref()
                    .is_some_and(|p| !p.trim().is_empty())
                    || !over.extra_args.is_empty())
        }) {
            return Some(
                "Reset the provider’s executable and argument overrides to use a named account.",
            );
        }
        if provider == "antigravity" && !cli.is_some_and(tempa_acp::antigravity_profile_supported) {
            return Some(tempa_acp::ISOLATION_UNAVAILABLE);
        }
        None
    }

    fn choose_provider_for_account(&self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let providers = [
            (
                "codex",
                "Codex (ChatGPT)",
                self.known_cli("codex").is_some(),
                self.named_profile_blocker("codex", self.known_cli("codex").as_deref()),
                CODEX_SETUP_URL,
            ),
            (
                "claude-code",
                "Claude Code",
                self.known_cli("claude-code").is_some(),
                self.named_profile_blocker("claude-code", self.known_cli("claude-code").as_deref()),
                CLAUDE_SETUP_URL,
            ),
            (
                "antigravity",
                "Antigravity",
                self.known_cli("antigravity").is_some(),
                self.named_profile_blocker("antigravity", self.known_cli("antigravity").as_deref()),
                AGY_SETUP_URL,
            ),
        ];
        window.open_dialog(cx, move |dialog, _, _| {
            let panel =
                v_flex()
                    .gap_2()
                    .child(
                        div().text_sm().child(
                            "Choose a provider. Sign-in stays in that account’s own profile.",
                        ),
                    )
                    .children(providers.iter().map(
                        |&(id, label, installed, blocker, setup_url)| {
                            let selected = owner.clone();
                            h_flex()
                                .gap_2()
                                .flex_wrap()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "choose-account-provider-{id}"
                                    )))
                                    .outline()
                                    .label(if installed {
                                        label.to_owned()
                                    } else {
                                        format!("{label} · CLI not found")
                                    })
                                    .disabled(!installed || blocker.is_some())
                                    .on_click(
                                        move |_, window, cx| {
                                            window.close_dialog(cx);
                                            let _ = selected.update(cx, |this, cx| {
                                                if id == "codex" {
                                                    this.choose_codex_login(None, true, window, cx);
                                                } else {
                                                    this.add_account(id, window, cx);
                                                }
                                            });
                                        },
                                    ),
                                )
                                .when_some(blocker.filter(|_| installed), |row, blocker| {
                                    row.child(div().text_xs().child(blocker))
                                })
                                .when(!installed, |row| {
                                    row.child(
                                        Button::new(SharedString::from(format!(
                                            "setup-account-provider-{id}"
                                        )))
                                        .ghost()
                                        .label("Setup guide")
                                        .on_click(move |_, _, cx| cx.open_url(setup_url)),
                                    )
                                })
                        },
                    ));
            dialog.title("Add account").child(panel).footer(
                Button::new("cancel-add-provider")
                    .ghost()
                    .label("Cancel")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
        });
    }

    /// A choice is offered only where the existing official CLI supports
    /// multiple methods. Cancel before choosing creates no profile.
    fn choose_codex_login(
        &self,
        existing: Option<AuthTarget>,
        can_go_back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let panel =
                v_flex()
                    .gap_2()
                    .child(div().text_sm().child(
                        "Tempa will open the official sign-in for this isolated Codex account.",
                    ))
                    .children(
                        [
                            (
                                CliLoginMethod::Browser,
                                "codex-login-browser",
                                "Sign in with ChatGPT",
                            ),
                            (
                                CliLoginMethod::DeviceCode,
                                "codex-login-device",
                                "Use a device code",
                            ),
                        ]
                        .into_iter()
                        .map(|(method, id, label)| {
                            let selected = owner.clone();
                            let target = existing.clone();
                            Button::new(id)
                                .when(method == CliLoginMethod::Browser, |button| button.primary())
                                .when(method == CliLoginMethod::DeviceCode, |button| {
                                    button.ghost()
                                })
                                .label(label)
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = selected.update(cx, |this, cx| {
                                        if let Some(target) = &target {
                                            if let Some(cli) = this.known_cli("codex") {
                                                this.sign_in_using(
                                                    target.clone(),
                                                    &cli,
                                                    method,
                                                    window,
                                                    cx,
                                                );
                                            }
                                        } else {
                                            this.add_account_using("codex", method, window, cx);
                                        }
                                    });
                                })
                        }),
                    )
                    .child(div().text_xs().child(
                        "Device codes must be enabled in your ChatGPT account or workspace.",
                    ));
            let back = owner.clone();
            dialog.title("Connect Codex").child(panel).footer(
                h_flex()
                    .gap_2()
                    .when(can_go_back, |row| {
                        row.child(
                            Button::new("back-account-provider")
                                .outline()
                                .label("Back")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = back.update(cx, |this, cx| {
                                        this.choose_provider_for_account(window, cx)
                                    });
                                }),
                        )
                    })
                    .child(
                        Button::new("cancel-codex-login-method")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
        });
    }

    /// Adds a Tempa account to managed provider `id` and opens its sign-in.
    fn add_account(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if id == "codex" && !self.auth_terminal_running(cx) && self.known_cli(id).is_some() {
            self.choose_codex_login(None, false, window, cx);
        } else {
            self.add_account_using(id, CliLoginMethod::Browser, window, cx);
        }
    }

    fn add_account_using(
        &mut self,
        id: &str,
        method: CliLoginMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.auth_terminal_running(cx) {
            return;
        }
        self.confirm_signout = None;
        self.confirm_remove = None;
        let Some(cli) = self.known_cli(id) else {
            self.notice =
                Some("Couldn't add an account: the CLI was not found. Check again.".into());
            cx.notify();
            return;
        };
        if let Some(reason) = self.named_profile_blocker(id, Some(&cli)) {
            self.notice = Some(reason.into());
            cx.notify();
            return;
        }
        let created = if owns_named_disconnect(id) {
            self.engine.add_pending_provider_account(id)
        } else {
            self.engine.add_provider_account(id, "")
        };
        match created {
            Ok(account) => {
                self.notice = None;
                self.refresh_agents();
                cx.emit(SettingsEvent::ProvidersChanged);
                if let Some(target) = self.account_target(&account) {
                    self.auth.insert(
                        target.key(),
                        AuthProbe {
                            cli: Some(cli.clone()),
                            status: AuthStatus::SignedOut,
                        },
                    );
                    self.sign_in_using(target, &cli, method, window, cx);
                }
            }
            Err(e) => self.notice = Some(format!("Couldn't add an account: {e}").into()),
        }
        cx.notify();
    }

    /// Opens the vendor CLI's sign-in for `target` in the auth terminal.
    fn sign_in(
        &mut self,
        target: AuthTarget,
        cli: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target.provider == "codex" && target.account.is_some() {
            self.choose_codex_login(Some(target), false, window, cx);
        } else {
            self.sign_in_using(target, cli, CliLoginMethod::Browser, window, cx);
        }
    }

    fn sign_in_using(
        &mut self,
        target: AuthTarget,
        cli: &Path,
        method: CliLoginMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm_signout = None;
        self.confirm_remove = None;
        if target.account.is_some()
            && let Some(reason) = self.named_profile_blocker(&target.provider, Some(cli))
        {
            self.notice = Some(reason.into());
            cx.notify();
            return;
        }
        match login_command_with_method(&target.provider, cli, &target.profile(), method) {
            Some(command) => {
                self.open_cli_terminal(target, command, window, cx);
                if method == CliLoginMethod::DeviceCode {
                    self.show_auth_terminal = true;
                }
            }
            None => self.notice = Some("This provider has no CLI sign-in.".into()),
        }
    }

    /// Makes `account` the one new connections of its provider run on.
    fn use_account(&mut self, account: &ProviderAccount, cx: &mut Context<Self>) {
        match self
            .engine
            .set_active_provider_account(&account.provider_id, &account.id)
        {
            Ok(()) => {
                self.notice = None;
                self.status = Some(format!("New chats now use {}.", account.label).into());
                self.refresh_agents();
                cx.emit(SettingsEvent::ProvidersChanged);
            }
            Err(e) => self.notice = Some(format!("Couldn't switch accounts: {e}").into()),
        }
        cx.notify();
    }

    fn edit_account_label(
        &mut self,
        account: ProviderAccount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.account_label_input.update(cx, |input, cx| {
            input.set_value(account.label.clone(), window, cx);
            input.focus(window, cx);
        });
        self.editing_account_label = Some(account);
        cx.notify();
    }

    pub(super) fn save_account_label(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.editing_account_label.clone() else {
            return;
        };
        let name = read_text(&self.account_label_input, cx);
        match self
            .engine
            .rename_provider_account(&account.provider_id, &account.id, &name)
        {
            Ok(()) => {
                self.editing_account_label = None;
                self.notice = None;
                self.refresh_agents();
                cx.emit(SettingsEvent::ProvidersChanged);
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't rename the account: {error}").into())
            }
        }
        cx.notify();
    }

    fn disconnect_named_account(
        &mut self,
        account: ProviderAccount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.account_target(&account) else {
            return;
        };
        let key = target.key();
        if self.signing_out.contains(&key) || self.probing.contains(&key) {
            return;
        }
        self.confirm_signout = None;
        self.confirm_remove = None;
        self.notice = None;
        self.usage.close_if(&key);
        if self
            .editing_account_label
            .as_ref()
            .is_some_and(|a| a.id == account.id)
        {
            self.editing_account_label = None;
        }
        let cli = self.known_cli(&account.provider_id);
        if account.provider_id != "antigravity"
            && let Some(reason) = self.named_profile_blocker(&account.provider_id, cli.as_deref())
        {
            self.notice = Some(reason.into());
            cx.notify();
            return;
        }
        let fallback: Vec<_> = self
            .accounts
            .get(&account.provider_id)
            .into_iter()
            .flatten()
            .filter(|other| {
                other.id != account.id
                    && !self
                        .signing_out
                        .contains(&auth_key(&other.provider_id, Some(&other.id)))
                    && self
                        .auth
                        .get(&auth_key(&other.provider_id, Some(&other.id)))
                        .is_some_and(|p| is_signed_in(Some(&p.status)))
            })
            .map(|other| other.id.clone())
            .collect();
        let engine = self.engine.clone();
        let finished = key.clone();
        self.signing_out.insert(key.clone());
        let task = cx.spawn_in(window, async move |this, cx| {
            let provider = account.provider_id.clone();
            let id = account.id.clone();
            let result = cx
                .background_spawn(async move {
                    engine.disconnect_provider_account(&provider, &id, cli.as_deref(), &fallback)
                })
                .await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.signing_out.remove(&finished);
                this.signout_tasks.remove(&finished);
                match result {
                    Ok(()) => {
                        this.auth.remove(&finished);
                        this.auth_tasks.remove(&finished);
                        this.probing.remove(&finished);
                        this.status = Some(
                            format!("Signed out of {} and removed it from Tempa.", account.label)
                                .into(),
                        );
                        this.refresh_agents();
                        cx.emit(SettingsEvent::ProviderAuthChanged {
                            provider: account.provider_id,
                            account_id: Some(account.id),
                            status: None,
                        });
                        cx.emit(SettingsEvent::ProvidersChanged);
                    }
                    Err(error) => {
                        this.status = None;
                        this.notice = Some(
                            format!(
                                "Couldn't sign out of {}: {error}. The profile was kept.",
                                account.label
                            )
                            .into(),
                        );
                        this.probe_target(target, cx);
                    }
                }
                cx.notify();
            });
        });
        self.signout_tasks.insert(key, task);
        cx.notify();
    }

    /// Signs `account` out through its CLI, when Tempa knows the CLI, then
    /// deletes its config home. Off the UI thread.
    fn remove_account(
        &mut self,
        account: ProviderAccount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm_remove = None;
        let Some(target) = self.account_target(&account) else {
            return;
        };
        let key = target.key();
        self.usage.close_if(&key);
        if self
            .auth_terminal_target
            .as_ref()
            .is_some_and(|t| t.key() == key)
        {
            self.auth_terminal = None;
            self.auth_terminal_target = None;
        }
        let was_signed_in = matches!(
            self.auth.get(&key).map(|p| &p.status),
            Some(AuthStatus::SignedIn { .. }) | Some(AuthStatus::Unknown { .. })
        );
        let cli = self.known_cli(&account.provider_id);
        let remove_key = key.clone();
        self.signing_out.insert(key.clone());
        let task = cx.spawn_in(window, async move |this, cx| {
            let job = target.clone();
            let signed_out = cx
                .background_spawn(async move {
                    if !was_signed_in {
                        Ok(())
                    } else {
                        match &cli {
                            Some(cli) => logout(&job.provider, cli, &job.profile()),
                            None => Err(std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                "the CLI was not found",
                            )),
                        }
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, _, cx| {
                let removed = this
                    .engine
                    .remove_provider_account(&account.provider_id, &account.id);
                this.signing_out.remove(&remove_key);
                this.signout_tasks.remove(&remove_key);
                this.auth.remove(&remove_key);
                this.auth_tasks.remove(&remove_key);
                this.probing.remove(&remove_key);
                this.refresh_agents();
                cx.emit(SettingsEvent::ProvidersChanged);
                match (removed, signed_out) {
                    (Err(e), _) => {
                        this.notice = Some(format!("Couldn't remove the account: {e}").into())
                    }
                    (Ok(()), Ok(())) => {
                        this.notice = None;
                        this.status = Some(format!("Removed {}.", account.label).into());
                    }
                    (Ok(()), Err(e)) => {
                        // The folder is gone; on macOS a Claude Code Keychain
                        // item may remain under "Claude Code-credentials-…".
                        this.notice = Some(
                            format!(
                                "Removed {}, but its CLI sign-out failed: {e}",
                                account.label
                            )
                            .into(),
                        );
                    }
                }
                cx.notify();
            });
        });
        self.signout_tasks.insert(key, task);
        cx.notify();
    }

    /// Sends the pasted verification code or callback URL to the running auth CLI.
    pub(super) fn submit_auth_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = read_text(&self.auth_code_input, cx);
        if code.is_empty() {
            return;
        }
        if let Some(auth) = &self.auth_terminal {
            auth.view
                .update(cx, |terminal, _| terminal.send_text(&format!("{code}\n")));
            clear_input(&self.auth_code_input, window, cx);
            self.status = Some("Code submitted. Finishing sign-in…".into());
            cx.notify();
        }
    }

    /// Human-readable label for a sign-in target (e.g. "Claude Code · Account 1").
    fn auth_target_label(&self, target: &AuthTarget) -> SharedString {
        let provider_name = self
            .agents
            .iter()
            .find(|a| a.id == target.provider)
            .map(|a| a.label.as_str())
            .unwrap_or(target.provider.as_str());
        match &target.account {
            Some(account) => format!("{provider_name} · {}", account.label).into(),
            None => provider_name.to_owned().into(),
        }
    }

    /// Opens (or replaces) the guided sign-in flow on the vendor CLI `command`,
    /// run directly without a shell. The raw terminal stays hidden by default.
    fn open_cli_terminal(
        &mut self,
        target: AuthTarget,
        command: CliCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.auth_terminal_running(cx) {
            self.notice = Some("Finish or cancel the current sign-in first.".into());
            cx.notify();
            return;
        }
        let agy_login = if target.provider == "antigravity" && target.account.is_some() {
            let Some(attempt) = target
                .profile()
                .dir
                .and_then(|dir| AntigravityLoginAttempt::begin(dir, &command))
            else {
                self.notice = Some(tempa_acp::ISOLATION_UNAVAILABLE.into());
                cx.notify();
                return;
            };
            Some(attempt)
        } else {
            None
        };
        // Drop an already-exited terminal before acquiring another lease.
        self.auth_terminal = None;
        self.auth_terminal_target = None;
        let profile_use = match target.account.as_ref() {
            Some(account) => match self
                .engine
                .use_provider_profile(&account.provider_id, &account.id)
            {
                Ok(lease) => Some(lease),
                Err(error) => {
                    self.notice = Some(format!("Couldn't start sign-in: {error}").into());
                    cx.notify();
                    return;
                }
            },
            None => None,
        };
        self.confirm_signout = None;
        self.confirm_remove = None;
        self.usage.close_if(&target.key());
        self.show_auth_terminal = false;
        clear_input(&self.auth_code_input, window, cx);
        let label = self.auth_target_label(&target);
        let title = command_line(&command.program, &command.args);
        let program = command.program.to_string_lossy().into_owned();
        let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        let cwd = self.terminal_cwd();
        let view = cx.new(|cx| {
            let mut terminal = TerminalView::with_command_env(
                cwd,
                &program,
                &args,
                command.env,
                command.env_remove,
                window,
                cx,
            );
            terminal.set_auto_open_urls(true);
            terminal
        });
        let probe_target = target.clone();
        let exited = cx.subscribe(&view, move |this, _, event: &TerminalExited, cx| {
            let cancelling = this
                .auth_terminal
                .as_ref()
                .is_some_and(|auth| auth.cancelling);
            let exited_successfully = !cancelling && event.0 == Some(0);
            let confirmed_local = exited_successfully
                && agy_login
                    .as_ref()
                    .is_none_or(|attempt| attempt.record_success().unwrap_or(false));
            if let Some(auth) = this.auth_terminal.as_mut() {
                auth._profile_use = None;
            }
            if cancelling || matches!(event.0, None | Some(0)) {
                this.auth_terminal = None;
                this.auth_terminal_target = None;
                this.status = Some(
                    if cancelling {
                        "Sign-in cancelled."
                    } else if confirmed_local {
                        "Checking this account’s sign-in."
                    } else {
                        "Sign-in did not finish for this profile. You can retry or discard it."
                    }
                    .into(),
                );
            } else if let Some(auth) = this.auth_terminal.as_mut() {
                auth.exit_error = event.0;
                this.show_auth_terminal = true;
            }
            this.probe_target(probe_target.clone(), cx);
            cx.notify();
        });
        let observed = cx.observe(&view, |_, _, cx| cx.notify());
        self.auth_terminal_target = Some(target);
        self.auth_terminal = Some(AuthTerminal {
            label,
            title: title.into(),
            view,
            _exited: Some(exited),
            _observed: observed,
            exit_error: None,
            _profile_use: profile_use,
            cancelling: false,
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
        if self.auth_terminal_running(cx) {
            self.notice = Some("Finish or cancel the current sign-in first.".into());
            cx.notify();
            return;
        }
        self.show_auth_terminal = false;
        clear_input(&self.auth_code_input, window, cx);
        let cwd = self.terminal_cwd();
        let view = cx.new(|cx| {
            let mut terminal = TerminalView::new(cwd, window, cx);
            terminal.set_auto_open_urls(true);
            terminal
        });
        view.update(cx, |terminal, _| {
            terminal.send_text(&format!("{command}\n"))
        });
        let observed = cx.observe(&view, |_, _, cx| cx.notify());
        self.auth_terminal_target = None;
        self.auth_terminal = Some(AuthTerminal {
            label: command.clone().into(),
            title: command.into(),
            view,
            _exited: None,
            _observed: observed,
            exit_error: None,
            _profile_use: None,
            cancelling: false,
        });
        cx.notify();
    }

    /// Signs `target`'s account out through its CLI (off the UI thread). A
    /// CLI that needs interaction runs in the auth terminal instead.
    fn sign_out(&mut self, target: AuthTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_signout = None;
        let Some(cli) = self.known_cli(&target.provider) else {
            self.notice = Some("Couldn't sign out: the CLI was not found. Check again.".into());
            cx.notify();
            return;
        };
        let key = target.key();
        self.usage.close_if(&key);
        let remove_key = key.clone();
        self.signing_out.insert(key.clone());
        let task = cx.spawn_in(window, async move |this, cx| {
            let (job, job_cli) = (target.clone(), cli.clone());
            let result = cx
                .background_spawn(async move { logout(&job.provider, &job_cli, &job.profile()) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.signing_out.remove(&remove_key);
                this.signout_tasks.remove(&remove_key);
                match result {
                    Ok(()) => {
                        this.status = Some("Signed out.".into());
                        this.notice = None;
                        this.probe_target(target.clone(), cx);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
                        match logout_command(&target.provider, &cli, &target.profile()) {
                            Some(command) => {
                                this.open_cli_terminal(target.clone(), command, window, cx)
                            }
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

    /// One agent card/row in the Agents section. Multi-account providers show
    /// their connected accounts cleanly nested underneath; single-account
    /// providers show status and sign-in right in the header.
    fn render_agent_row(
        &self,
        agent: &AgentChoice,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = look.muted;
        let managed = !agent.offline && is_managed_provider(&agent.id);
        let probe = self.auth.get(&agent.id);
        let unavailable =
            !agent.offline && (!agent.available || probe.is_some_and(|p| p.cli.is_none()));
        let accounts = self.accounts.get(&agent.id).cloned().unwrap_or_default();
        let target = self.default_target(&agent.id);
        let key = target.key();
        let is_probing = self.probing.contains(&key);
        let is_signing_out = self.signing_out.contains(&key);
        let status = probe.map(|p| &p.status);
        let signed_in_accounts = accounts
            .iter()
            .filter(|a| {
                is_signed_in(
                    self.auth
                        .get(&auth_key(&agent.id, Some(&a.id)))
                        .map(|p| &p.status),
                )
            })
            .count();

        let codex = !agent.offline && agent.id == "codex";
        let installation = if agent.offline {
            "Demo"
        } else if unavailable {
            "Setup needed"
        } else {
            "Installed"
        };
        let installation_color = if !agent.offline && !unavailable {
            look.added
        } else {
            muted
        };
        let badge = if agent.offline {
            "Works offline".to_owned()
        } else if managed || owns_named_disconnect(&agent.id) {
            match accounts.len() {
                0 => "No Tempa accounts".to_owned(),
                n if agent.id == "antigravity" => {
                    format!("{signed_in_accounts} of {n} local sign-ins saved")
                }
                n => format!("{signed_in_accounts} of {n} signed in"),
            }
        } else if is_signing_out {
            "Signing out…".to_owned()
        } else if is_probing {
            "Checking account…".to_owned()
        } else if let Some(probe) = probe.filter(|p| p.cli.is_some()) {
            format!("Terminal account: {}", status_label(&probe.status))
        } else if unavailable {
            "CLI or launch command not found".to_owned()
        } else {
            "Account status not reported".to_owned()
        };

        let cli = probe.and_then(|p| p.cli.as_deref());
        let login = cli
            .filter(|_| {
                !managed
                    && !owns_named_disconnect(&agent.id)
                    && can_show_sign_in(&agent.id, status, is_signing_out)
            })
            .and_then(|cli| login_command(&agent.id, cli, &target.profile()));
        let can_logout = !managed
            && !owns_named_disconnect(&agent.id)
            && cli.is_some_and(|cli| logout_command(&agent.id, cli, &target.profile()).is_some());
        let confirming = self.confirm_signout.as_deref() == Some(key.as_str());
        let multi_account = !agent.offline && supports_accounts(&agent.id);
        let blocker = self.named_profile_blocker(&agent.id, cli);
        let can_add_now = multi_account && can_show_add_account(cli.is_some()) && blocker.is_none();
        let badge = blocker.map_or(badge, str::to_owned);
        // Don't show both "+ Add account" and "Add login" on OpenCode when already signed in.
        let show_header_login = !(multi_account && can_add_now && is_signed_in(status));

        let header = h_flex()
            .px_3p5()
            .py_3()
            .gap_3()
            .items_center()
            .flex_wrap()
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(124.))
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .items_center()
                            .child(div().text_sm().font_medium().child(if codex {
                                "Codex (ChatGPT)".to_owned()
                            } else {
                                agent.label.clone()
                            }))
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .text_xs()
                                    .text_color(installation_color)
                                    .bg(installation_color.opacity(0.12))
                                    .child(installation),
                            ),
                    )
                    .child(div().text_xs().text_color(muted).truncate().child(badge)),
            )
            .when(
                !confirming
                    && if owns_named_disconnect(&agent.id) {
                        self.sign_in_only
                    } else {
                        can_add_now
                    },
                |row| {
                    let id = agent.id.clone();
                    let is_primary = managed && accounts.is_empty();
                    row.child(
                        Button::new(SharedString::from(format!("add-account-{}", agent.id)))
                            .small()
                            .icon(IconName::Plus)
                            .label("Add account")
                            .disabled(!can_add_now || self.auth_terminal_running(cx))
                            .when(is_primary, |b| b.primary())
                            .when(!is_primary, |b| b.outline())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.add_account(&id, window, cx)
                            })),
                    )
                },
            )
            .when_some(
                login.filter(|_| show_header_login && !confirming),
                |row, command| {
                    let target = target.clone();
                    let label = sign_in_button_label(&agent.id, status);
                    row.child(
                        Button::new(SharedString::from(format!("signin-{}", agent.id)))
                            .outline()
                            .small()
                            .label(label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_cli_terminal(target.clone(), command.clone(), window, cx)
                            })),
                    )
                },
            )
            .when(
                can_show_sign_out(can_logout, status, is_probing, is_signing_out) && !confirming,
                |row| {
                    let key = key.clone();
                    row.child(
                        Button::new(SharedString::from(format!("signout-{}", agent.id)))
                            .ghost()
                            .small()
                            .label("Sign out")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm_signout = Some(key.clone());
                                cx.notify();
                            })),
                    )
                },
            )
            .when(can_logout && confirming && !is_signing_out, |row| {
                let target = target.clone();
                row.child(
                    Button::new(SharedString::from(format!("signout-confirm-{}", agent.id)))
                        .danger()
                        .small()
                        .label("Confirm")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.sign_out(target.clone(), window, cx)
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("signout-cancel-{}", agent.id)))
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_signout = None;
                            cx.notify();
                        })),
                )
            })
            .when(
                !is_probing && !is_signing_out && !agent.offline && !unavailable,
                |row| {
                    let id = agent.id.clone();
                    row.child(
                        Button::new(SharedString::from(format!("check-{}", agent.id)))
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .accessibility_label("Check status")
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.probe_provider(&id, cx)),
                            ),
                    )
                },
            );

        let header = v_flex().child(header)
            .children(self.release_controls(&agent.id, look, cx))
            .when(codex, |col| {
            let hint = if unavailable && cli.is_some() {
                "Codex is installed. To start chats, make sure Node.js (npx) or your configured adapter is on PATH, then choose Refresh."
            } else if unavailable {
                "Install the Codex CLI and Node.js (npx), then choose Refresh. You can add a separate ChatGPT login for each account."
            } else {
                "Choose Add account for each ChatGPT login, then pick that account in a new chat. Plain Codex uses your terminal login."
            };
            col.child(v_flex().px_3p5().pb_3().gap_1p5()
                .child(div().text_xs().text_color(muted).child(hint))
                .when(unavailable, |help| help.child(h_flex().child(
                    Button::new("codex-setup-guide").small().outline().label("Codex setup guide")
                        .on_click(|_, _, cx| cx.open_url(CODEX_SETUP_URL)),
                ))))
        });
        if !multi_account || accounts.is_empty() {
            return header.into_any_element();
        }
        let active_id = managed
            .then(|| agent.account.as_ref().map(|a| a.id.clone()))
            .flatten();
        let border = look.border;
        v_flex()
            .child(header)
            .child(
                v_flex()
                    .bg(look.bg.opacity(0.45))
                    .border_t_1()
                    .border_color(border)
                    .children(accounts.iter().enumerate().map(|(ix, account)| {
                        let active = active_id.as_deref() == Some(account.id.as_str());
                        div()
                            .when(ix > 0, |d| d.border_t_1().border_color(border))
                            .child(self.render_account_row(account, managed, active, cli, look, cx))
                    })),
            )
            .into_any_element()
    }

    /// One Tempa account under a provider that supports isolated accounts.
    fn render_account_row(
        &self,
        account: &ProviderAccount,
        managed: bool,
        active: bool,
        cli: Option<&Path>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if owns_named_disconnect(&account.provider_id) {
            return self.render_named_account_row(account, managed, active, cli, look, cx);
        }
        let Some(target) = self.account_target(account) else {
            return div().into_any_element();
        };
        let key = target.key();
        let probe = self.auth.get(&key);
        let status = probe.map(|p| &p.status);
        let is_probing = self.probing.contains(&key);
        let is_signing_out = self.signing_out.contains(&key);
        let connected_email = status.and_then(extract_email);
        let display_name = if is_default_account_label(&account.label) {
            connected_email
                .clone()
                .unwrap_or_else(|| account.label.clone())
        } else {
            account.label.clone()
        };
        let (badge, color) = if is_signing_out {
            ("Signing out…".to_owned(), look.muted)
        } else if is_probing {
            ("Checking…".to_owned(), look.muted)
        } else {
            match probe {
                Some(probe) if is_signed_in(Some(&probe.status)) => {
                    // Avoid repeating the email when the account name already displays it.
                    let text = match &probe.status {
                        AuthStatus::SignedIn { detail: Some(d) }
                            if !display_name.eq_ignore_ascii_case(d)
                                && connected_email.as_deref() != Some(display_name.as_str()) =>
                        {
                            d.clone()
                        }
                        _ => "Signed in".to_owned(),
                    };
                    (text, look.added)
                }
                Some(probe) => (status_label(&probe.status), look.muted),
                None => ("Not checked".to_owned(), look.muted),
            }
        };
        let confirming_signout = self.confirm_signout.as_deref() == Some(key.as_str());
        let confirming_remove = self.confirm_remove.as_deref() == Some(key.as_str());
        let confirming_any = confirming_signout || confirming_remove;
        let can_logout = cli.is_some_and(|cli| {
            logout_command(&account.provider_id, cli, &target.profile()).is_some()
                || account.provider_id == "antigravity"
        });
        let row =
            h_flex()
                .flex_wrap()
                .pl_7()
                .pr_3p5()
                .py_2()
                .gap_2()
                .items_center()
                .child(Icon::new(IconName::User).xsmall().text_color(look.muted))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(div().text_sm().truncate().child(display_name))
                        .when(managed && active, |row| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(look.added.opacity(0.14))
                                    .text_xs()
                                    .text_color(look.added)
                                    .child("Default"),
                            )
                        }),
                )
                .when(!confirming_any, |row| {
                    row.child(div().text_xs().text_color(color).child(badge))
                })
                .when(
                    managed && !active && is_signed_in(status) && !confirming_any,
                    |row| {
                        let account = account.clone();
                        row.child(
                            Button::new(SharedString::from(format!("use-account-{key}")))
                                .ghost()
                                .small()
                                .label("Set default")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.use_account(&account, cx)
                                })),
                        )
                    },
                )
                .when_some(
                    cli.filter(|_| {
                        !confirming_any
                            && can_show_sign_in(&account.provider_id, status, is_signing_out)
                    })
                    .map(Path::to_path_buf),
                    |row, cli| {
                        let target = target.clone();
                        let label = sign_in_button_label(&account.provider_id, status);
                        row.child(
                            Button::new(SharedString::from(format!("account-signin-{key}")))
                                .outline()
                                .small()
                                .label(label)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.sign_in(target.clone(), &cli, window, cx)
                                })),
                        )
                    },
                )
                .when(
                    can_show_sign_out(can_logout, status, is_probing, is_signing_out)
                        && !confirming_any,
                    |row| {
                        let key = key.clone();
                        row.child(
                            Button::new(SharedString::from(format!("account-signout-{key}")))
                                .ghost()
                                .small()
                                .label("Sign out")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.confirm_remove = None;
                                    this.confirm_signout = Some(key.clone());
                                    cx.notify();
                                })),
                        )
                    },
                )
                .when(confirming_signout && !is_signing_out, |row| {
                    let target = target.clone();
                    row.child(
                        Button::new(SharedString::from(format!("account-signout-confirm-{key}")))
                            .danger()
                            .small()
                            .label("Sign out")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.sign_out(target.clone(), window, cx)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("account-signout-cancel-{key}")))
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_signout = None;
                                cx.notify();
                            })),
                    )
                })
                .when(!confirming_any && !is_signing_out, |row| {
                    let key = key.clone();
                    row.child(
                        Button::new(SharedString::from(format!("account-remove-{key}")))
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .accessibility_label("Remove account")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm_signout = None;
                                this.confirm_remove = Some(key.clone());
                                cx.notify();
                            })),
                    )
                })
                .when(confirming_remove && !is_signing_out, |row| {
                    let account = account.clone();
                    row.child(
                        Button::new(SharedString::from(format!("account-remove-confirm-{key}")))
                            .danger()
                            .small()
                            .label(remove_confirm_label(status))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.remove_account(account.clone(), window, cx)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("account-remove-cancel-{key}")))
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_remove = None;
                                cx.notify();
                            })),
                    )
                })
                .when(!confirming_any && !is_probing && !is_signing_out, |row| {
                    let target = target.clone();
                    row.child(
                        Button::new(SharedString::from(format!("account-check-{key}")))
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .accessibility_label("Check status")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.probe_target(target.clone(), cx)
                            })),
                    )
                });
        v_flex().child(row).into_any_element()
    }

    fn render_named_account_row(
        &self,
        account: &ProviderAccount,
        managed: bool,
        active: bool,
        cli: Option<&Path>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(target) = self.account_target(account) else {
            return div().into_any_element();
        };
        let key = target.key();
        let status = self.auth.get(&key).map(|probe| &probe.status);
        let blocker = self.named_profile_blocker(&account.provider_id, cli);
        let local_login = blocker.is_none() && is_signed_in(status);
        let probing = self.probing.contains(&key);
        let signing_out = self.signing_out.contains(&key);
        let auth_in_flight = self
            .auth_terminal_target
            .as_ref()
            .is_some_and(|target| target.key() == key)
            && self.auth_terminal_running(cx);
        let in_use = self
            .engine
            .provider_profile_busy(&account.provider_id, &account.id)
            .unwrap_or(true);
        let can_disconnect = !probing
            && !signing_out
            && !auth_in_flight
            && !in_use
            && (account.provider_id == "antigravity" || (cli.is_some() && blocker.is_none()));
        let editing = self.editing_account_label.as_ref().is_some_and(|other| {
            other.id == account.id && other.provider_id == account.provider_id
        });
        let confirming = self.confirm_signout.as_deref() == Some(&key);
        let display_name = account.label.clone();
        let remove_label = if local_login {
            "Sign out"
        } else if account.provider_id == "antigravity" && blocker.is_some() {
            "Remove local profile"
        } else {
            "Discard"
        };
        let badge = if signing_out {
            "Signing out…"
        } else if auth_in_flight {
            "Signing in…"
        } else if let Some(reason) = blocker {
            reason
        } else if probing {
            "Checking…"
        } else if account.provider_id == "antigravity" && local_login {
            "Scoped Google sign-in recorded locally"
        } else if matches!(status, Some(AuthStatus::Unknown { reason }) if reason == tempa_acp::ISOLATION_REAUTH_REQUIRED)
        {
            tempa_acp::ISOLATION_REAUTH_REQUIRED
        } else if matches!(status, Some(AuthStatus::Unknown { .. })) {
            "Verification unavailable"
        } else if local_login {
            "Signed in"
        } else {
            "Sign-in incomplete"
        };
        let mut row = h_flex()
            .pl_7()
            .pr_3p5()
            .py_2()
            .gap_2()
            .flex_wrap()
            .items_center()
            .child(Icon::new(IconName::User).xsmall().text_color(look.muted));
        if editing {
            return row
                .child(
                    Input::new(&self.account_label_input)
                        .small()
                        .aria_label("Account name"),
                )
                .child(
                    Button::new("save-provider-account-label")
                        .primary()
                        .small()
                        .label("Save")
                        .on_click(cx.listener(|this, _, _, cx| this.save_account_label(cx))),
                )
                .child(
                    Button::new("cancel-provider-account-label")
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.editing_account_label = None;
                            cx.notify();
                        })),
                )
                .into_any_element();
        }
        row = row.child(
            h_flex()
                .flex_1()
                .min_w(px(100.))
                .gap_2()
                .items_center()
                .child(div().text_sm().truncate().child(display_name))
                .when(managed && active, |row| {
                    row.child(div().text_xs().text_color(look.added).child("Default"))
                }),
        );
        if confirming {
            let account = account.clone();
            return row
                .child(
                    div()
                        .text_xs()
                        .text_color(look.muted)
                        .child(if account.provider_id == "antigravity" && blocker.is_some() {
                            "Remove this Tempa profile? Existing chats and your external Google sign-in stay."
                        } else {
                            "Remove this Tempa profile? Existing chats stay."
                        }),
                )
                .child(
                    Button::new(SharedString::from(format!("account-signout-confirm-{key}")))
                        .danger()
                        .small()
                        .label(remove_label)
                        .disabled(!can_disconnect)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.disconnect_named_account(account.clone(), window, cx)
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("account-signout-cancel-{key}")))
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_signout = None;
                            cx.notify();
                        })),
                )
                .into_any_element();
        }
        let named = account.clone();
        let edit = Button::new(SharedString::from(format!("rename-account-{key}")))
            .ghost()
            .small()
            .label("Rename")
            .disabled(signing_out)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.edit_account_label(named.clone(), window, cx)
            }));
        row = row
            .child(div().text_xs().text_color(look.muted).child(badge))
            .when(local_login, |row| row.child(edit));
        if !local_login
            && !signing_out
            && !probing
            && blocker.is_none()
            && let Some(cli) = cli
        {
            let (cli, target) = (cli.to_path_buf(), target.clone());
            row = row.child(
                Button::new(SharedString::from(format!("account-signin-{key}")))
                    .primary()
                    .small()
                    .label("Finish sign-in")
                    .disabled(self.auth_terminal_running(cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.sign_in(target.clone(), &cli, window, cx)
                    })),
            );
        }
        if in_use && !probing && !signing_out && !auth_in_flight {
            row = row.child(
                div()
                    .text_xs()
                    .text_color(look.muted)
                    .child("Account in use"),
            );
        }
        // A connected account's only authentication action is Sign out. A
        // partially added account can be completed or discarded explicitly.
        let action_key = key.clone();
        row.child(
            Button::new(SharedString::from(format!("account-signout-{key}")))
                .when(local_login, |button| button.outline())
                .when(!local_login, |button| button.ghost())
                .small()
                .label(remove_label)
                .disabled(!can_disconnect)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.confirm_remove = None;
                    this.confirm_signout = Some(action_key.clone());
                    cx.notify();
                })),
        )
        .into_any_element()
    }

    /// The "Agents" section: each installed provider in its own clean card,
    /// with the active guided sign-in card right at the top and unavailable/demo
    /// agents tucked into a collapsible disclosure in full Settings.
    pub(super) fn render_agents_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let mut visible_cards = Vec::new();
        let mut installed = 0usize;
        let mut signed_in = 0usize;
        let mut inactive_rows = Vec::new();
        for agent in &self.agents {
            let probe = self.auth.get(&agent.id);
            let unavailable =
                !agent.offline && (!agent.available || probe.is_some_and(|p| p.cli.is_none()));
            let row = self.render_agent_row(agent, &look, cx);
            if !agent.offline {
                installed += usize::from(!unavailable);
                if !is_managed_provider(&agent.id) && is_signed_in(probe.map(|p| &p.status)) {
                    signed_in += 1;
                }
                signed_in += self
                    .accounts
                    .get(&agent.id)
                    .into_iter()
                    .flatten()
                    .filter(|account| {
                        is_signed_in(
                            self.auth
                                .get(&auth_key(&agent.id, Some(&account.id)))
                                .map(|p| &p.status),
                        )
                    })
                    .count();
            }
            // Keep configured profiles discoverable even if an adapter disappears from PATH.
            let has_profiles = self
                .accounts
                .get(&agent.id)
                .is_some_and(|list| !list.is_empty());
            if !has_profiles
                && collapse_provider(self.sign_in_only, &agent.id, agent.offline, unavailable)
            {
                inactive_rows.push(row);
            } else {
                visible_cards.push(card(&look, vec![row]));
            }
        }
        let add = Button::new("choose-add-provider-account")
            .small()
            .primary()
            .icon(IconName::Plus)
            .label("Add account")
            .disabled(self.auth_terminal_running(cx))
            .on_click(
                cx.listener(|this, _, window, cx| this.choose_provider_for_account(window, cx)),
            );
        let refresh = Button::new("providers-refresh")
            .ghost()
            .small()
            .icon(IconName::RefreshCw)
            .label("Refresh")
            .on_click(cx.listener(|this, _, _, cx| {
                this.confirm_signout = None;
                this.confirm_remove = None;
                this.refresh_agents();
                this.probe_all_auth(cx);
                cx.notify();
            }))
            .into_any_element();

        let inactive_count = inactive_rows.len();
        let inactive_disclosure = (inactive_count > 0).then(|| {
            disclosure(
                "toggle-unavailable-agents",
                "Not Installed & Demo",
                Some(SharedString::from(format!("{inactive_count}"))),
                self.show_unavailable_agents,
                |this, _| this.show_unavailable_agents = !this.show_unavailable_agents,
                |_cx| card(&look, inactive_rows),
                &look,
                cx,
            )
        });

        let active_signin = (!self.sign_in_only)
            .then(|| self.render_active_auth_terminal(&look, cx))
            .flatten();

        let no_installed_agents = !self.sign_in_only && installed == 0;
        let body = v_flex()
            .gap_3()
            .when(!self.sign_in_only, |col| col.child(self.auto_release_control(&look, cx)))
            .when(!self.sign_in_only && installed > 0, |col| col.child(
                v_flex().px_0p5().gap_1()
                    .child(div().text_sm().font_medium().child(format!(
                        "{installed} installed · {signed_in} signed in"
                    )))
                    .child(div().text_xs().text_color(look.muted).child(
                        "Open Usage at the bottom of the sidebar to see separate provider and account limits."
                    ))
            ))
            .when(no_installed_agents, |col| {
                let help = v_flex().gap_2().p_4().rounded(look.radius)
                    .border_1().border_color(look.border).bg(look.surface)
                    .child(div().text_sm().font_medium().child("No installed agents detected"))
                    .child(div().text_xs().text_color(look.muted)
                        .child("Browse available agents, or install a provider’s CLI and choose Refresh to detect it."))
                    .child(h_flex().child(Button::new("browse-registry-empty").outline().small()
                        .label("Browse the ACP Registry")
                        .on_click(cx.listener(|this, _, window, cx| this.open_group(Group::Registry, window, cx)))));
                col.child(help)
            })
            .children(active_signin)
            .children(visible_cards)
            .children(inactive_disclosure)
            .into_any_element();

        section_with_action(
            &look,
            Group::Providers.title(),
            Some(
                h_flex()
                    .gap_1()
                    .when(!self.sign_in_only, |row| row.child(add))
                    .child(refresh)
                    .into_any_element(),
            ),
            body,
        )
    }

    /// Guided UI card for an active sign-in flow: opens the browser link, shows
    /// any device code, lets the user paste a verification code / callback URL
    /// without touching a terminal, and keeps the raw terminal hidden behind a toggle.
    fn render_active_auth_terminal(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mono = look.mono.clone();
        let muted = look.muted;
        let accent = look.accent;
        let border = look.border;
        let show_terminal = self.show_auth_terminal;
        self.auth_terminal.as_ref().map(|auth| {
            let (label, command, terminal) = (&auth.label, &auth.title, &auth.view);
            let detected_url = terminal.read(cx).detected_url();
            let terminal_text = terminal.read(cx).copy_text();
            let device_code = extract_device_code(&terminal_text);
            let copy_view = terminal.clone();
            let exit_error = auth.exit_error;
            let cancelling = auth.cancelling;

            let step1 = match detected_url {
                Some(url) => {
                    let open_url = url.clone();
                    let copy_url = url.clone();
                    v_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("1. Complete sign-in in your browser (opened automatically)."),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Button::new("auth-open-link")
                                        .primary()
                                        .small()
                                        .icon(IconName::ExternalLink)
                                        .label("Open Sign-in Page")
                                        .on_click(move |_, _, cx| cx.open_url(&open_url)),
                                )
                                .child(
                                    Button::new("auth-copy-link")
                                        .outline()
                                        .small()
                                        .icon(IconName::Copy)
                                        .label("Copy link")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_url.clone(),
                                            ));
                                            this.status = Some("Sign-in link copied.".into());
                                            cx.notify();
                                        })),
                                ),
                        )
                        .into_any_element()
                }
                None => h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().size(px(7.)).rounded_full().bg(accent))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Starting sign-in… Your browser will open automatically when ready."),
                    )
                    .into_any_element(),
            };

            let code_chip = device_code.map(|code| {
                let copy_code = code.clone();
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded(px(6.))
                    .bg(look.bg)
                    .border_1()
                    .border_color(border)
                    .child(div().text_xs().text_color(muted).child("One-time code:"))
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .font_semibold()
                            .font_family(mono.clone())
                            .child(code),
                    )
                    .child(
                        Button::new("auth-copy-device-code")
                            .outline()
                            .small()
                            .icon(IconName::Copy)
                            .label("Copy code")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_code.clone()));
                                this.status = Some("Device code copied.".into());
                                cx.notify();
                            })),
                    )
            });

            let step2 = v_flex()
                .gap_1p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("2. If the browser gives you a code or redirect URL, paste it here:"),
                )
                .child(
                    h_flex()
                        .gap_2p5()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.auth_code_input).px_3().h(theme::layout::input_h())),
                        )
                        .child(
                            Button::new("auth-submit-code")
                                .primary()
                                .small()
                                .label("Submit")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_auth_code(window, cx)
                                })),
                        ),
                );

            v_flex()
                .rounded(look.radius)
                .border_1()
                .border_color(accent.opacity(0.45))
                .bg(look.surface)
                .overflow_hidden()
                .child(
                    h_flex()
                        .px_3p5()
                        .py_2p5()
                        .gap_2()
                        .items_center()
                        .border_b_1()
                        .border_color(border)
                        .child(Icon::new(IconName::KeyRound).small().text_color(accent))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_semibold()
                                .child(format!("Sign in · {label}")),
                        )
                        .child(
                            Button::new("auth-toggle-terminal")
                                .ghost()
                                .small()
                                .icon(IconName::SquareTerminal)
                                .label(if show_terminal {
                                    "Hide terminal"
                                } else {
                                    "Show terminal"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_auth_terminal = !this.show_auth_terminal;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("auth-terminal-close")
                                .ghost()
                                .small()
                                .icon(IconName::Close)
                                .accessibility_label("Cancel sign-in")
                                .disabled(cancelling)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.auth_terminal_target.is_some() && this.auth_terminal_running(cx)
                                        && let Some(auth) = this.auth_terminal.as_mut()
                                    {
                                        auth.cancelling = true;
                                        auth.view.update(cx, |terminal, _| {
                                            terminal.set_auto_open_urls(false);
                                            terminal.terminate();
                                        });
                                        this.status = Some("Cancelling sign-in…".into());
                                    } else {
                                        this.auth_terminal = None;
                                        this.show_auth_terminal = false;
                                        if let Some(target) = this.auth_terminal_target.take() {
                                            this.probe_target(target, cx);
                                        }
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    v_flex()
                        .p_4()
                        .gap_3()
                        .when_some(exit_error, |col, code| {
                            col.child(
                                div()
                                    .text_xs()
                                    .text_color(look.faint)
                                    .child(format!(
                                        "Sign-in exited with code {code}. Inspect terminal output below or try again."
                                    )),
                            )
                        })
                        .child(step1)
                        .children(code_chip)
                        .child(step2),
                )
                .when(show_terminal, |card| {
                    card.child(
                        v_flex()
                            .border_t_1()
                            .border_color(border)
                            .child(
                                h_flex()
                                    .px_3()
                                    .py_1()
                                    .gap_2()
                                    .items_center()
                                    .bg(look.bg)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .font_family(mono.clone())
                                            .text_color(muted)
                                            .child(format!("$ {command}")),
                                    )
                                    .child(
                                        Button::new("auth-terminal-copy")
                                            .ghost()
                                            .small()
                                            .icon(IconName::Copy)
                                            .label("Copy log")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let text = copy_view.read(cx).copy_text();
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    text,
                                                ));
                                                this.status =
                                                    Some("Copied terminal output.".into());
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(div().h(px(220.)).w_full().child(terminal.clone())),
                    )
                })
                .into_any_element()
        })
    }

    /// Quick sign-in shortcuts and the terminal a sign-in or sign-out runs in (used by onboarding).
    pub(super) fn render_auth_terminal_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let muted = look.muted;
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
        let auth_panel = self.render_active_auth_terminal(&look, cx);
        section_with_action(
            &look,
            "Interactive Auth Terminal",
            None,
            v_flex()
                .gap_2()
                .child(quick_auth)
                .children(auth_panel)
                .into_any_element(),
        )
    }

    pub(super) fn render_providers_tab(&self, cx: &mut Context<Self>) -> Sections {
        let look = Look::new(cx);
        let mono = look.mono.clone();
        let muted = look.muted;

        // Built-in providers are the non-offline agents that are not custom.
        let builtin: Vec<&AgentChoice> = self
            .agents
            .iter()
            .filter(|a| !a.offline && !self.custom_providers.iter().any(|c| c.id == a.id))
            .collect();

        let override_count = self.settings.provider_overrides.len();
        let override_badge =
            (override_count > 0).then(|| SharedString::from(format!("{override_count} active")));
        let overrides_disclosure = disclosure(
            "toggle-binary-overrides",
            "Binary Path Overrides",
            override_badge,
            self.show_overrides,
            |this, _| this.show_overrides = !this.show_overrides,
            |cx| {
                v_flex()
                    .gap_3()
                    .child(
                        div().text_xs().text_color(muted).child(
                            "Pick a provider to override its binary path or extra arguments.",
                        ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .children(builtin.iter().map(|agent| {
                                let id = agent.id.clone();
                                let selected =
                                    self.override_provider.as_deref() == Some(id.as_str());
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
                            .flex_wrap()
                            .items_end()
                            .gap_2p5()
                            .child(labeled_field(&look, "Executable path", &self.override_path))
                            .child(labeled_field(&look, "Extra arguments", &self.override_args)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("override-save")
                                    .primary()
                                    .small()
                                    .label("Save override")
                                    .disabled(self.override_provider.is_none())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_override(false, window, cx)
                                    })),
                            )
                            .child(
                                Button::new("override-reset")
                                    .outline()
                                    .small()
                                    .label("Reset override")
                                    .disabled(self.override_provider.is_none())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_override(true, window, cx)
                                    })),
                            ),
                    )
                    .into_any_element()
            },
            &look,
            cx,
        );

        // Registry agents are managed in the ACP Registry disclosure.
        let custom_rows: Vec<AnyElement> = self
            .custom_providers
            .iter()
            .filter(|provider| provider.registry.is_none())
            .map(|provider| {
                let id = provider.id.clone();
                let cmd = format!("{} {}", provider.program, provider.args.join(" "));
                h_flex()
                    .px_3p5()
                    .py_2p5()
                    .gap_2()
                    .items_center()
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
                            .accessibility_label(format!("Remove {}", provider.label))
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

        let registry_total = self.registry.entries.len();
        let registry_added = self
            .registry
            .entries
            .iter()
            .filter(|e| e.installed_version.is_some())
            .count();
        let registry_badge: Option<SharedString> = if self.registry.loading {
            Some("Loading…".into())
        } else if registry_total > 0 {
            Some(format!("{registry_total} available · {registry_added} added").into())
        } else {
            None
        };
        let registry_disclosure = disclosure(
            "toggle-acp-registry",
            "ACP Registry",
            registry_badge,
            self.show_registry,
            |this, _| this.show_registry = !this.show_registry,
            |cx| self.render_registry_section(&look, cx),
            &look,
            cx,
        );

        let quick_auth_disclosure = disclosure(
            "toggle-quick-auth",
            "CLI Sign-in Shortcuts",
            None,
            self.show_quick_auth,
            |this, _| this.show_quick_auth = !this.show_quick_auth,
            |cx| {
                h_flex()
                    .gap_2()
                    .items_center()
                    .children(QUICK_AUTH.iter().map(|&(label, command)| {
                        Button::new(SharedString::from(format!("quick-{label}")))
                            .outline()
                            .small()
                            .icon(IconName::SquareTerminal)
                            .label(label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_shell_terminal(command.to_owned(), window, cx)
                            }))
                    }))
                    .into_any_element()
            },
            &look,
            cx,
        );

        let add_custom_btn = Button::new("toggle-add-custom-provider")
            .ghost()
            .small()
            .icon(if self.show_add_custom_provider {
                IconName::Close
            } else {
                IconName::Plus
            })
            .label(if self.show_add_custom_provider {
                "Cancel"
            } else {
                "Add provider"
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.show_add_custom_provider = !this.show_add_custom_provider;
                cx.notify();
            }))
            .into_any_element();

        let custom_section = section_with_action(
            &look,
            "Custom ACP Providers",
            Some(add_custom_btn),
            v_flex()
                .gap_2()
                .child(if custom_rows.is_empty() {
                    div()
                        .px_3p5()
                        .py_3()
                        .rounded(look.radius)
                        .border_1()
                        .border_color(look.border)
                        .bg(look.surface)
                        .text_xs()
                        .text_color(muted)
                        .child("No custom providers. Add one if your ACP agent runs from a local executable.")
                        .into_any_element()
                } else {
                    card(&look, custom_rows)
                })
                .when(self.show_add_custom_provider, |this| {
                    this.child(
                        v_flex()
                            .p_4()
                            .gap_3()
                            .rounded(look.radius)
                            .border_1()
                            .border_color(look.border)
                            .bg(look.surface)
                            .child(
                                h_flex().flex_wrap().items_end()
                                    .gap_2p5()
                                    .child(
                                        labeled_field(&look, "Provider name", &self.new_label),
                                    )
                                    .child(
                                        labeled_field(&look, "Executable", &self.new_program),
                                    ),
                            )
                            .child(
                                h_flex().flex_wrap().items_end()
                                    .gap_2p5()
                                    .child(
                                        labeled_field(&look, "Arguments (optional)", &self.new_args),
                                    )
                                    .child(
                                        labeled_field(&look, "Default model (optional)", &self.new_model),
                                    )
                                    .child(
                                        Button::new("add-custom-provider")
                                            .primary()
                                            .small()
                                            .label("Add")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.add_custom_provider(window, cx)
                                            })),
                                    ),
                            ),
                    )
                })
                .into_any_element(),
        );

        let section_providers = self.render_agents_section(cx);
        vec![
            (Group::Providers, section_providers),
            (Group::Custom, custom_section),
            (Group::Registry, registry_disclosure),
            (Group::Overrides, overrides_disclosure),
            (Group::Login, quick_auth_disclosure),
        ]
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
    fn chatgpt_setup_stays_visible_even_before_codex_is_detected() {
        assert!(!collapse_provider(false, "codex", false, true));
        assert!(!collapse_provider(false, "codex", false, false));
        assert!(collapse_provider(false, "gemini", false, true));
        assert!(collapse_provider(false, "tempa-demo", true, false));
        assert!(!collapse_provider(false, "opencode", false, false));
        assert!(!collapse_provider(true, "gemini", false, true));
    }

    #[gpui_kit::test]
    fn settings_offers_setup_then_add_account_without_expanding_hidden_agents(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{base::Root, size, test::TestWindowExt as _};
        use tempa_engine::Engine;

        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let mut view = None;
        cx.update(gpui_kit::init);
        let handle = cx.open_window(size(px(1280.), px(800.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine, None, window, cx);
                this.tab = super::super::SettingsTab::Providers;
                this.agents = this
                    .engine
                    .agents()
                    .into_iter()
                    .filter(|a| a.id == "codex")
                    .collect();
                this.agents[0].available = false;
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("codex-setup-guide").is_some());
            assert!(window.try_find("add-account-codex").is_none());
            assert!(window.find("choose-add-provider-account").visible());

            // A completed refresh now sees both components. Never launch a real login.
            view.update(app, |this, cx| {
                this.agents[0].available = true;
                this.auth.insert(
                    "codex".into(),
                    AuthProbe {
                        cli: Some(PathBuf::from("offline-login-fixture-not-run")),
                        status: AuthStatus::SignedOut,
                    },
                );
                cx.notify();
            });
            window.render_frame(app);
            assert!(window.try_find("codex-setup-guide").is_none());
            assert!(window.try_find("add-account-codex").is_none());
            assert!(window.try_find("signin-codex").is_none());
            assert!(window.try_find("signout-codex").is_none());

            // T3-inspired native path: one Add → provider → optional method.
            // Back and Cancel don't create a profile or invoke even the mock CLI.
            window.click("choose-add-provider-account", app);
            window.render_frame(app);
            assert!(window.find("choose-account-provider-codex").visible());
            assert_eq!(
                window
                    .find("choose-account-provider-antigravity")
                    .disabled(),
                Some(true)
            );
            assert!(window.find("setup-account-provider-antigravity").visible());
            window.click("choose-account-provider-codex", app);
            window.render_frame(app);
            assert!(window.find("codex-login-browser").visible());
            assert!(window.find("codex-login-device").visible());
            assert!(window.find("back-account-provider").visible());
            assert!(
                view.read(app)
                    .engine
                    .provider_accounts("codex")
                    .unwrap()
                    .is_empty()
            );
            window.click("back-account-provider", app);
            window.render_frame(app);
            assert!(window.find("choose-account-provider-codex").visible());
            window.click("cancel-add-provider", app);
            assert!(!window.has_active_dialog(app));
            assert!(
                view.read(app)
                    .engine
                    .provider_accounts("codex")
                    .unwrap()
                    .is_empty()
            );
            assert!(view.read(app).auth_terminal.is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn installed_antigravity_without_contract_cannot_add_or_reauth_a_profile(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{base::Root, size, test::TestWindowExt as _};
        use tempa_engine::Engine;
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let profile = engine.add_pending_provider_account("antigravity").unwrap();
        let for_window = engine.clone();
        let mut view = None;
        cx.update(gpui_kit::init);
        let window = cx.open_window(size(px(1180.), px(840.)), |window, app| {
            let settings = app.new(|cx| {
                let mut s = SettingsView::new_unprobed(for_window, None, window, cx);
                s.tab = super::super::SettingsTab::Providers;
                s.refresh_agents();
                s.agents.retain(|agent| agent.id == "antigravity");
                s.agents[0].available = true;
                s.auth.insert(
                    "antigravity".into(),
                    AuthProbe {
                        cli: Some("/fake/agy".into()),
                        status: AuthStatus::SignedOut,
                    },
                );
                s.auth.insert(
                    auth_key("antigravity", Some(&profile.id)),
                    AuthProbe {
                        cli: Some("/fake/agy".into()),
                        status: AuthStatus::SignedIn { detail: None },
                    },
                );
                s
            });
            view = Some(settings.clone());
            Root::new(settings, window, app)
        });
        let view = view.unwrap();
        cx.update_window(window.into(), |_, w, app| {
            w.render_frame(app);
            let key = auth_key("antigravity", Some(&profile.id));
            assert!(
                w.try_find(SharedString::from(format!("account-signin-{key}")))
                    .is_none()
            );
            assert!(
                w.find(SharedString::from(format!("account-signout-{key}")))
                    .visible()
            );
            w.click("choose-add-provider-account", app);
            w.render_frame(app);
            assert_eq!(
                w.find("choose-account-provider-antigravity").disabled(),
                Some(true)
            );
            assert!(view.read(app).auth_terminal.is_none());
            assert_eq!(engine.provider_accounts("antigravity").unwrap().len(), 1);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn account_rows_offer_one_logout_and_rename_for_verified_providers(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{base::Root, size, test::TestWindowExt as _};
        use tempa_engine::Engine;

        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path()).unwrap();
        let mut profiles = Vec::new();
        for (provider, count) in [("claude-code", 12), ("codex", 2)] {
            let first = engine.add_provider_account(provider, "Primary").unwrap();
            for n in 1..count {
                engine
                    .add_provider_account(provider, &format!("Team {n}"))
                    .unwrap();
            }
            profiles.push(first);
        }
        let mut view = None;
        let for_window = engine.clone();
        cx.update(gpui_kit::init);
        let handle = cx.open_window(size(px(1280.), px(920.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(for_window, None, window, cx);
                this.tab = super::super::SettingsTab::Providers;
                this.refresh_agents();
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        for account in profiles {
            let provider = account.provider_id.clone();
            let key = auth_key(&provider, Some(&account.id));
            let add = SharedString::from(format!("add-account-{provider}"));
            let sign_in = SharedString::from(format!("account-signin-{key}"));
            let sign_out = SharedString::from(format!("account-signout-{key}"));
            let remove = SharedString::from(format!("account-remove-{key}"));
            let rename = SharedString::from(format!("rename-account-{key}"));
            let cancel = SharedString::from(format!("account-signout-cancel-{key}"));
            cx.update_window(handle.into(), |_, window, app| {
                view.update(app, |this, cx| {
                    this.agents = engine
                        .agents()
                        .into_iter()
                        .filter(|agent| agent.id == provider)
                        .collect();
                    this.agents[0].available = true;
                    this.auth.insert(
                        provider.clone(),
                        AuthProbe {
                            cli: Some(PathBuf::from("fake-vendor-cli")),
                            status: AuthStatus::SignedOut,
                        },
                    );
                    this.auth.insert(
                        key.clone(),
                        AuthProbe {
                            cli: Some(PathBuf::from("fake-vendor-cli")),
                            status: AuthStatus::SignedIn { detail: None },
                        },
                    );
                    cx.notify();
                });
                window.render_frame(app);
                assert!(window.try_find(add).is_none());
                assert!(window.find("choose-add-provider-account").visible());
                assert!(window.find(sign_out.clone()).disabled() != Some(true));
                assert!(window.try_find(sign_in).is_none());
                assert!(window.try_find(remove).is_none());
                window.click(sign_out, app);
                window.render_frame(app);
                window.click(cancel, app);
                assert_eq!(
                    engine.provider_accounts(&provider).unwrap().len(),
                    if provider == "claude-code" { 12 } else { 2 }
                );
                window.render_frame(app);
                window.click(rename, app);
                view.update(app, |this, cx| {
                    this.account_label_input
                        .update(cx, |input, cx| input.set_value("Personal test", window, cx));
                });
                window.render_frame(app);
                window.click("save-provider-account-label", app);
                assert_eq!(
                    engine.provider_accounts(&provider).unwrap()[0].label,
                    "Personal test"
                );
            })
            .unwrap();
        }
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
    fn auth_keys_tell_tempa_accounts_from_the_default_account() {
        assert_eq!(auth_key("codex", None), "codex");
        assert_eq!(
            auth_key("claude-code", Some("account2")),
            "claude-code/account2"
        );
        let target = AuthTarget {
            provider: "claude-code".to_owned(),
            account: None,
            dir: Some(PathBuf::from("/p/acct")),
        };
        assert_eq!(target.profile().dir, Some(Path::new("/p/acct")));
    }

    #[test]
    fn terminal_title_drops_the_cli_directory() {
        let args = ["auth".to_owned(), "login".to_owned()];
        assert_eq!(
            command_line(Path::new("/usr/local/bin/claude"), &args),
            "claude auth login"
        );
    }

    #[test]
    fn sign_out_button_requires_signed_in_and_idle_state() {
        let signed_in = AuthStatus::SignedIn { detail: None };
        let signed_out = AuthStatus::SignedOut;
        let unknown = AuthStatus::Unknown {
            reason: "err".to_owned(),
        };

        assert!(can_show_sign_out(true, Some(&signed_in), false, false));
        assert!(!can_show_sign_out(false, Some(&signed_in), false, false));
        assert!(!can_show_sign_out(true, Some(&signed_out), false, false));
        assert!(!can_show_sign_out(true, Some(&unknown), false, false));
        assert!(!can_show_sign_out(true, None, false, false));
        assert!(!can_show_sign_out(true, Some(&signed_in), true, false));
        assert!(!can_show_sign_out(true, Some(&signed_in), false, true));
    }

    #[test]
    fn sign_in_button_hides_when_signed_in_except_opencode() {
        let signed_in = AuthStatus::SignedIn { detail: None };
        let signed_out = AuthStatus::SignedOut;
        let unknown = AuthStatus::Unknown {
            reason: "err".to_owned(),
        };

        assert!(can_show_sign_in("claude-code", Some(&signed_out), false));
        assert!(can_show_sign_in("claude-code", Some(&unknown), false));
        assert!(can_show_sign_in("claude-code", None, false));
        assert!(!can_show_sign_in("claude-code", Some(&signed_in), false));
        assert!(!can_show_sign_in("claude-code", Some(&signed_out), true));

        assert!(can_show_sign_in("opencode", Some(&signed_in), false));
        assert!(!can_show_sign_in("opencode", Some(&signed_in), true));
        assert_eq!(
            sign_in_button_label("opencode", Some(&signed_in)),
            "Add login"
        );
        assert_eq!(
            sign_in_button_label("opencode", Some(&signed_out)),
            "Sign in"
        );
        assert_eq!(sign_in_button_label("codex", Some(&signed_in)), "Sign in");
    }

    #[test]
    fn remove_confirm_label_reflects_signed_in_state() {
        let signed_in = AuthStatus::SignedIn { detail: None };
        let signed_out = AuthStatus::SignedOut;
        let unknown = AuthStatus::Unknown {
            reason: "err".to_owned(),
        };

        assert_eq!(
            remove_confirm_label(Some(&signed_in)),
            "Sign out and remove"
        );
        assert_eq!(remove_confirm_label(Some(&signed_out)), "Remove");
        assert_eq!(remove_confirm_label(Some(&unknown)), "Remove");
        assert_eq!(remove_confirm_label(None), "Remove");
    }

    #[test]
    fn add_account_allowed_whenever_cli_is_available() {
        assert!(can_show_add_account(true));
        assert!(!can_show_add_account(false));
    }

    #[test]
    fn extract_email_parses_plain_and_annotated_details() {
        assert_eq!(
            extract_email(&AuthStatus::SignedIn {
                detail: Some("a@b.c".into())
            }),
            Some("a@b.c".to_owned())
        );
        assert_eq!(
            extract_email(&AuthStatus::SignedIn {
                detail: Some("me@x.dev (Google OAuth)".into())
            }),
            Some("me@x.dev".to_owned())
        );
        assert_eq!(
            extract_email(&AuthStatus::SignedIn {
                detail: Some("2 credentials".into())
            }),
            None
        );
        assert_eq!(extract_email(&AuthStatus::SignedOut), None);
    }

    #[test]
    fn default_account_label_matches_placeholder_only() {
        assert!(is_default_account_label("Account 1"));
        assert!(is_default_account_label("Account 12"));
        assert!(!is_default_account_label("Work"));
        assert!(!is_default_account_label("me@x.dev"));
        assert!(!is_default_account_label("Account "));
    }

    #[test]
    fn extract_device_code_finds_oauth_codes() {
        assert_eq!(
            extract_device_code("Enter one-time code ABCD-1234 in your browser."),
            Some("ABCD-1234".to_owned())
        );
        assert_eq!(
            extract_device_code("No code here, only 2026-1217 or plain-text."),
            None
        );
    }
}
