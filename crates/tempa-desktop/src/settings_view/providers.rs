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
use tempa_engine::{AgentChoice, CustomProviderConfig, ProviderOverride};

use super::{Look, SettingsEvent, SettingsView, card, clear_input, read_text, section, slugify};
use crate::terminal_view::TerminalView;

/// Auth shortcuts shown as a quick row: `(button label, command line)`.
const QUICK_AUTH: [(&str, &str); 2] = [
    ("gh auth login", "gh auth login"),
    ("glab auth login", "glab auth login"),
];

/// The shell command that signs in to the provider with preset id `id`.
/// Custom and unlisted providers run their own binary.
pub(super) fn auth_command(id: &str, program: &str) -> String {
    match id {
        "agy" => "agy",
        "claude-code" => "claude",
        "opencode" => "opencode",
        "gemini" => "gemini",
        "codex" => "codex login",
        _ => program,
    }
    .to_owned()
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
        cx.emit(SettingsEvent::ProvidersChanged);
    }

    /// Opens (or replaces) the inline terminal and types `command` into it.
    fn open_auth_terminal(&mut self, command: String, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| self.engine.data_dir().to_path_buf());
        let view = cx.new(|cx| TerminalView::new(cwd, window, cx));
        view.update(cx, |terminal, _| {
            terminal.send_text(&format!("{command}\n"))
        });
        window.focus(&view.read(cx).focus_handle(), cx);
        self.auth_terminal = Some((command.into(), view));
        cx.notify();
    }

    pub(super) fn render_providers_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = Look::new(cx);
        let mono = look.mono.clone();
        let muted = look.muted;

        let agent_rows = self
            .agents
            .iter()
            .map(|agent| {
                let cmd = if agent.launch.args.is_empty() {
                    agent.launch.program.clone()
                } else {
                    format!("{} {}", agent.launch.program, agent.launch.args.join(" "))
                };
                let (badge, color) = if agent.offline {
                    ("Offline demo", look.muted)
                } else if agent.available {
                    ("Installed", look.added)
                } else {
                    ("Not found", look.faint)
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
                    .when(!agent.offline, |row| {
                        let command = auth_command(&agent.id, &agent.launch.program);
                        row.child(
                            Button::new(SharedString::from(format!("auth-{}", agent.id)))
                                .outline()
                                .small()
                                .label("Sign in / Auth")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_auth_terminal(command.clone(), window, cx)
                                })),
                        )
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
                        this.open_auth_terminal(command.to_owned(), window, cx)
                    }))
            }));
        let auth_panel = self.auth_terminal.as_ref().map(|(command, terminal)| {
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
