//! Settings → Integrations → MCP servers: the list, the add form and the
//! servers found in the agents' own config files.

use std::collections::{BTreeSet, HashSet};

use crate::motion::Button;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Disableable as _, Sizable as _, button::ButtonVariants as _, h_flex, input::InputState,
    input::Textarea, input::TextareaState, switch::Switch, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use perihelion_engine::{
    AppSettings, EnvVar, FoundMcpServer, McpOauthClient, McpServerConfig, literal_args, replaced_by,
};

use super::provider_instance::{RowSet, VarRows};
use super::{
    Group, Look, SettingsView, card, clear_input, labeled_field, read_text, section_with_action,
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Transport {
    #[default]
    Command,
    Http,
    Sse,
}

/// The add form and what was found in the agents' files.
pub(super) struct McpPanel {
    name: Entity<InputState>,
    command: Entity<InputState>,
    args: Entity<TextareaState>,
    url: Entity<InputState>,
    transport: Transport,
    pub(super) env: VarRows,
    pub(super) headers: VarRows,
    found: Option<Vec<FoundMcpServer>>,
    looking: bool,
    /// The agent whose found servers are shown; all of them when `None`.
    agent_filter: Option<String>,
    /// The "OAuth client" of an HTTP server: ID, secret, issuer, token endpoint.
    oauth: [Entity<InputState>; 4],
    /// The ids of the servers Perihelion holds a sign-in for.
    signed_in: HashSet<String>,
    /// The one project the new server is for; every project when `None`.
    pub(super) only: Option<String>,
    /// The skills there are, for their switches.
    pub(super) skills: Vec<String>,
}

impl McpPanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let mut input = |placeholder: &'static str, cx: &mut Context<SettingsView>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let name = input("Name", cx);
        let command = input("Command (e.g. npx)", cx);
        let url = input("https://example.com/mcp", cx);
        let oauth = [
            "Client ID",
            "Client secret",
            "Issuer, if not the server's own",
            "Token endpoint, if not on the issuer's address",
        ]
        .map(|placeholder| input(placeholder, cx));
        let args = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .placeholder("One argument per line")
        });
        oauth[1].update(cx, |s, cx| s.set_masked(true, window, cx));
        Self {
            oauth,
            signed_in: HashSet::new(),
            only: None,
            skills: Vec::new(),
            name,
            command,
            args,
            url,
            transport: Transport::default(),
            env: VarRows::default(),
            headers: VarRows::default(),
            found: None,
            looking: false,
            agent_filter: None,
        }
    }
}

impl McpPanel {
    /// Whether the form for a new server holds anything.
    pub(super) fn typed(&self, cx: &App) -> bool {
        [&self.name, &self.command, &self.url]
            .into_iter()
            .chain(&self.oauth)
            .any(|input| !read_text(input, cx).is_empty())
            || !self.args.read(cx).value().trim().is_empty()
            || !self.env.is_empty()
            || !self.headers.is_empty()
    }
}

/// The server's command line or address. Never its values.
pub(super) fn summary(server: &McpServerConfig) -> String {
    if !server.url.is_empty() {
        let kind = if server.sse { "SSE" } else { "HTTP" };
        return format!("{kind} · {}", server.url);
    }
    std::iter::once(server.command.as_str())
        .chain(server.args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

impl SettingsView {
    /// The form as a server, ready for the engine to check.
    fn mcp_draft(&self, cx: &Context<Self>) -> McpServerConfig {
        let name = read_text(&self.mcp.name, cx);
        let remote = self.mcp.transport != Transport::Command;
        McpServerConfig {
            // The engine reuses the id of a server with this name, else makes one.
            id: String::new(),
            name,
            command: if remote {
                String::new()
            } else {
                read_text(&self.mcp.command, cx)
            },
            args: literal_args(&self.mcp.args.read(cx).value()),
            env: self.mcp.env.read(cx),
            enabled: true,
            url: if remote {
                read_text(&self.mcp.url, cx)
            } else {
                String::new()
            },
            sse: self.mcp.transport == Transport::Sse,
            headers: self.mcp.headers.read(cx),
            eager: false,
            oauth: self.mcp_oauth_draft(cx),
            project: (self.scoped().map(ToString::to_string)).or_else(|| self.mcp.only.clone()),
        }
    }

    fn mcp_oauth_draft(&self, cx: &Context<Self>) -> Option<McpOauthClient> {
        let [client_id, secret, issuer, token_endpoint] =
            self.mcp.oauth.each_ref().map(|input| read_text(input, cx));
        if self.mcp.transport != Transport::Http || client_id.is_empty() {
            return None;
        }
        Some(McpOauthClient {
            client_id,
            client_secret: (!secret.is_empty())
                .then(|| EnvVar {
                    name: "client_secret".into(),
                    value: secret,
                    sensitive: true,
                    ..EnvVar::default()
                })
                .into_iter()
                .collect(),
            issuer,
            token_endpoint,
        })
    }

    /// Runs an MCP change off the UI thread, as it may touch the Keychain.
    fn change_mcp(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(perihelion_engine::Engine) -> perihelion_engine::Result<AppSettings>
        + Send
        + 'static,
        done: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { change(engine) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(saved) => {
                        let servers = saved.mcp_servers;
                        this.adopt_saved(|s| s.mcp_servers.clone_from(&servers), cx);
                        this.notice = None;
                        this.load_mcp_sign_ins(cx);
                        done(this, window, cx);
                    }
                    Err(error) => {
                        this.status = None;
                        this.notice = Some(error.to_string().into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Which projects the new server is for.
    fn render_mcp_scope(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.projects.is_empty() || self.scoped().is_some() {
            return None;
        }
        let options = std::iter::once(("All projects".into(), None))
            .chain(
                self.projects
                    .iter()
                    .map(|project| (project.name.clone().into(), Some(project.id.to_string()))),
            )
            .collect();
        Some(self.pick(
            "mcp-only",
            "Projects",
            options,
            self.mcp.only.clone(),
            |this, only, _, cx| {
                this.mcp.only = only;
                cx.notify();
            },
            cx,
        ))
    }

    fn render_skills(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.mcp.skills.is_empty() {
            return None;
        }
        let rows = self
            .mcp
            .skills
            .iter()
            .map(|name| {
                let on = !self.settings.disabled_skills.contains(name);
                let skill = name.clone();
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .child(div().flex_1().min_w_0().text_sm().child(name.clone()))
                    .child(
                        Switch::new(SharedString::from(format!("skill-on-{name}")))
                            .accessibility_label(format!("Give agents the skill {name}"))
                            .checked(on)
                            .disabled(self.locked_by(&["disabled_skills"]).is_some())
                            .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                match this.engine.set_skill_disabled(&skill, !*on) {
                                    Ok(saved) => {
                                        let off = saved.disabled_skills;
                                        this.adopt_saved(
                                            |s| s.disabled_skills.clone_from(&off),
                                            cx,
                                        );
                                    }
                                    Err(error) => this.notice = Some(error.to_string().into()),
                                }
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .gap_2()
                .child(div().text_sm().child("Skills"))
                .child(
                    div()
                        .text_xs()
                        .text_color(look.muted)
                        .child(crate::workspace::project_overrides::SKILLS_NOTE),
                )
                .child(card(look, rows))
                .into_any_element(),
        )
    }

    /// Reads which servers hold a sign-in, and which skills there are, off the UI
    /// thread: it asks the Keychain.
    pub(super) fn load_mcp_sign_ins(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let root = self
            .projects
            .iter()
            .find(|project| {
                Some(&project.id) == (self.scope.project.as_ref()).or(self.current_project.as_ref())
            })
            .map(|project| std::path::PathBuf::from(&project.root_path));
        cx.spawn(async move |this, cx| {
            let (signed_in, skills) = cx
                .background_spawn(async move {
                    let skills = engine.skill_names(root.as_deref());
                    let servers = engine.settings().unwrap_or_default().mcp_servers;
                    let signed_in = servers
                        .into_iter()
                        .filter(|server| !server.url.is_empty() && engine.mcp_signed_in(server))
                        .map(|server| server.id)
                        .collect();
                    (signed_in, skills)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.mcp.signed_in = signed_in;
                this.mcp.skills = skills;
                cx.notify();
            });
        })
        .detach();
    }

    /// "Sign in" or "Sign out" for a server reached over HTTP with no key of its own.
    pub(super) fn render_mcp_sign_in_row(
        &self,
        server: &McpServerConfig,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let takes_sign_in = !server.url.is_empty()
            && !server.sse
            && !server
                .headers
                .iter()
                .any(|header| header.name.eq_ignore_ascii_case("authorization"));
        if !takes_sign_in {
            return None;
        }
        let signed_in = self.mcp.signed_in.contains(&server.id);
        let (server, name) = (server.clone(), server.name.clone());
        let label = if signed_in { "Sign out" } else { "Sign in" };
        Some(
            h_flex()
                .pt_1()
                .gap_2()
                .items_center()
                .child(
                    Button::new(SharedString::from(format!("mcp-sign-{}", server.id)))
                        .outline()
                        .small()
                        .label(label)
                        .accessibility_label(format!(
                            "{label} {} {name}",
                            if signed_in { "of" } else { "to" }
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let (engine, server) = (this.engine.clone(), server.clone());
                            if signed_in {
                                this.status = None;
                                cx.spawn(async move |this, cx| {
                                    let result = cx
                                        .background_spawn(
                                            async move { engine.sign_out_mcp(&server) },
                                        )
                                        .await;
                                    let _ = this.update(cx, |this, cx| {
                                        this.notice = result.err().map(Into::into);
                                        this.load_mcp_sign_ins(cx);
                                    });
                                })
                                .detach();
                                return;
                            }
                            let name = server.name.clone();
                            this.status = Some(
                                format!("Finish the sign-in to {name} in your browser.").into(),
                            );
                            cx.notify();
                            crate::mcp_sign_in::sign_in(
                                engine,
                                server,
                                cx,
                                move |this, result, cx| {
                                    match result {
                                        Ok(()) => {
                                            this.notice = None;
                                            this.status =
                                                Some(format!("Signed in to {name}.").into());
                                        }
                                        Err(why) => {
                                            this.status = None;
                                            this.notice = Some(why.into());
                                        }
                                    }
                                    this.load_mcp_sign_ins(cx);
                                },
                            );
                        })),
                )
                .when(signed_in, |row| {
                    row.child(div().text_xs().text_color(look.muted).child("Signed in"))
                })
                .into_any_element(),
        )
    }

    pub(super) fn add_mcp_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.mcp_draft(cx);
        self.change_mcp(
            window,
            cx,
            move |engine| engine.save_mcp_server(server),
            |this, window, cx| {
                this.reset_mcp_form(window, cx);
                this.show_add_mcp = false;
                this.status = Some("MCP server saved. New agent sessions get it.".into());
            },
        );
    }

    pub(super) fn reset_mcp_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [&self.mcp.name, &self.mcp.command, &self.mcp.url]
            .into_iter()
            .chain(&self.mcp.oauth)
        {
            clear_input(input, window, cx);
        }
        self.mcp
            .args
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.mcp.env = VarRows::default();
        self.mcp.headers = VarRows::default();
        self.mcp.transport = Transport::default();
        self.mcp.only = None;
    }

    /// Puts a found server in the form, to be checked and completed there.
    pub(super) fn fill_mcp_form(
        &mut self,
        server: &McpServerConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (input, text) in [
            (&self.mcp.name, server.name.clone()),
            (&self.mcp.command, server.command.clone()),
            (&self.mcp.url, server.url.clone()),
        ] {
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        let oauth = server.oauth.clone().unwrap_or_default();
        // Never the secret: it stays in the Keychain.
        for (input, text) in self.mcp.oauth.iter().zip([
            oauth.client_id,
            String::new(),
            oauth.issuer,
            oauth.token_endpoint,
        ]) {
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        let args = server.args.join("\n");
        self.mcp
            .args
            .update(cx, |s, cx| s.set_value(args, window, cx));
        self.mcp.env = VarRows::new(&server.env, false, window, cx);
        self.mcp.headers = VarRows::new(&server.headers, false, window, cx);
        self.mcp.transport = match (server.url.is_empty(), server.sse) {
            (true, _) => Transport::Command,
            (false, false) => Transport::Http,
            (false, true) => Transport::Sse,
        };
        self.mcp.only.clone_from(&server.project);
        self.show_add_mcp = true;
        cx.notify();
    }

    pub(super) fn look_for_mcp_servers(&mut self, cx: &mut Context<Self>) {
        self.mcp.looking = true;
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { engine.found_mcp_servers() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.mcp.looking = false;
                this.mcp.found = Some(found);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_mcp_form(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let transport = self.mcp.transport;
        let choices = [
            (Transport::Command, "mcp-transport-command", "Command"),
            (Transport::Http, "mcp-transport-http", "HTTP"),
            (Transport::Sse, "mcp-transport-sse", "SSE"),
        ]
        .map(|(value, id, label)| {
            Button::new(id)
                .small()
                .label(label)
                .when(transport == value, |b| b.primary())
                .when(transport != value, |b| b.outline())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mcp.transport = value;
                    cx.notify();
                }))
        });
        let caption = |text: &'static str| div().text_xs().text_color(look.muted).child(text);
        v_flex()
            .p_4()
            .gap_3()
            .rounded(look.radius)
            .border_1()
            .border_color(look.border)
            .bg(look.surface)
            .child(caption(
                "A matching server name replaces the existing configuration. Use ${NAME} to read an environment variable when a session starts.",
            ))
            .child(caption(
                "Tokens in arguments or URLs are stored as plain text, and other processes can see arguments. Use an environment variable or header marked sensitive instead.",
            ))
            .children(self.render_mcp_scope(cx))
            .child(h_flex().gap_1().children(choices))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_end()
                    .gap_2p5()
                    .child(labeled_field(look, "Server name", &self.mcp.name))
                    .child(match transport {
                        Transport::Command => {
                            labeled_field(look, "Command", &self.mcp.command)
                        }
                        _ => labeled_field(look, "URL", &self.mcp.url),
                    }),
            )
            .map(|form| match transport {
                Transport::Command => form
                    .child(
                        v_flex()
                            .gap_1()
                            .min_w(px(140.))
                            .child(caption("Arguments, one per line (optional)"))
                            .child(
                                Textarea::new(&self.mcp.args)
                                    .aria_label("Arguments, one per line"),
                            ),
                    )
                    .child(caption("Environment variables (optional)"))
                    .child(self.render_var_rows(
                        RowSet::McpEnv,
                        &self.mcp.env,
                        "Add variable",
                        false,
                        look,
                        cx,
                    )),
                _ => form
                    .child(caption(
                        "Headers (optional). Values are kept in the macOS Keychain. Only agents that support remote servers get this one.",
                    ))
                    .child(self.render_var_rows(
                        RowSet::McpHeaders,
                        &self.mcp.headers,
                        "Add header",
                        true,
                        look,
                        cx,
                    )),
            })
            .when(transport == Transport::Http, |form| {
                let [client_id, secret, issuer, token_endpoint] = &self.mcp.oauth;
                form.child(caption("OAuth client (optional)"))
                    .child(caption(
                        "Use a client you registered with the server, for servers such as \
                         Google's that don't let Perihelion register one.",
                    ))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .items_end()
                            .gap_2p5()
                            .child(labeled_field(look, "Client ID", client_id))
                            .child(labeled_field(look, "Client secret", secret)),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .items_end()
                            .gap_2p5()
                            .child(labeled_field(look, "Issuer", issuer))
                            .child(labeled_field(look, "Token endpoint", token_endpoint)),
                    )
            })
            .child(
                h_flex().justify_end().child(
                    Button::new("mcp-add")
                        .primary()
                        .small()
                        .label("Add MCP server")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_mcp_server(window, cx)
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_found_mcp(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        // Each source reads "Agent · file".
        let agent = |source: &str| {
            source
                .split_once(" · ")
                .map_or(source, |(a, _)| a)
                .to_owned()
        };
        let agents: BTreeSet<String> = self
            .mcp
            .found
            .iter()
            .flatten()
            .flat_map(|found| found.sources.iter().map(|source| agent(source)))
            .collect();
        let shown = self
            .mcp
            .agent_filter
            .clone()
            .filter(|chosen| agents.contains(chosen));
        let filter = (agents.len() > 1).then(|| {
            let options = std::iter::once(("All agents".into(), None))
                .chain(
                    agents
                        .into_iter()
                        .map(|name| (name.clone().into(), Some(name))),
                )
                .collect();
            self.pick(
                "mcp-found-agent",
                "Show servers from",
                options,
                shown.clone(),
                |this, chosen, _, cx| {
                    this.mcp.agent_filter = chosen;
                    cx.notify();
                },
                cx,
            )
        });
        let rows: Vec<AnyElement> = self
            .mcp
            .found
            .iter()
            .flatten()
            .enumerate()
            .filter(|(_, found)| {
                shown
                    .as_ref()
                    .is_none_or(|chosen| found.sources.iter().any(|s| agent(s) == *chosen))
            })
            .map(|(ix, found)| {
                let server = found.server.clone();
                // The same rule the save uses to replace a server.
                let added = replaced_by(&self.settings.mcp_servers, &server.name, None).is_some();
                let mut about = found.sources.join(", ");
                if found.needs_values() {
                    about.push_str(" · enter its values again");
                }
                if !server.enabled {
                    about.push_str(" · turned off there");
                }
                // What adding it would change, said before it is added.
                let mut changes = Vec::new();
                if let Some(project) = &found.project {
                    changes.push(format!(
                        "Set up for {project} only. Perihelion gives it to every project."
                    ));
                }
                if !found.dropped.is_empty() {
                    changes.push(format!(
                        "Perihelion doesn't keep these settings: {}.",
                        found.dropped.join(", ")
                    ));
                }
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(server.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(look.mono.clone())
                                    .text_color(look.muted)
                                    .truncate()
                                    .child(summary(&server)),
                            )
                            .child(div().text_xs().text_color(look.muted).child(about))
                            .children(changes.into_iter().map(|change| {
                                div().text_xs().text_color(look.muted).child(change)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("mcp-found-{ix}")))
                            .outline()
                            .small()
                            .label(if added { "Added" } else { "Add" })
                            .accessibility_label(format!("Add {}", server.name))
                            .disabled(added)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let mut server = server.clone();
                                server.enabled = true;
                                this.fill_mcp_form(&server, window, cx);
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child("Found in your agents"))
                            .child(div().text_xs().text_color(look.muted).child(
                                "Servers from your agents' own configs. Adding one copies it to \
                                 Perihelion without changing their files.",
                            )),
                    )
                    .children(filter)
                    .child(
                        Button::new("mcp-look")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .label(if self.mcp.looking {
                                "Looking…"
                            } else {
                                "Look for servers"
                            })
                            .disabled(self.mcp.looking)
                            .on_click(cx.listener(|this, _, _, cx| this.look_for_mcp_servers(cx))),
                    ),
            )
            .when(self.mcp.looking && self.mcp.found.is_none(), |col| {
                col.child(
                    div()
                        .text_xs()
                        .text_color(look.muted)
                        .child("Reading your agents' configs…"),
                )
            })
            .when(!rows.is_empty(), |col| col.child(card(look, rows)))
            .when(self.mcp.found.as_ref().is_some_and(Vec::is_empty), |col| {
                col.child(div().text_xs().text_color(look.muted).child(
                    "No MCP servers found. None of Claude Code, Codex, Cursor, OpenCode, \
                             Kiro, Antigravity or fx names one in its config.",
                ))
            })
            .into_any_element()
    }

    pub(super) fn render_mcp_section(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let muted = look.muted;
        let rows: Vec<AnyElement> = self
            .settings
            .mcp_servers
            .iter()
            .map(|server| {
                let id = server.id.clone();
                let toggle_id = id.clone();
                let hidden = server.env.len() + server.headers.len();
                let startup = server.url.is_empty().then(|| {
                    let id = server.id.clone();
                    h_flex()
                        .pt_1()
                        .gap_2()
                        .items_center()
                        .child(
                            Switch::new(SharedString::from(format!("mcp-eager-{id}")))
                                .accessibility_label(format!(
                                    "Start {} with every session",
                                    server.name
                                ))
                                .checked(server.eager)
                                .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                    let (id, on) = (id.clone(), *checked);
                                    this.change_mcp(
                                        window,
                                        cx,
                                        move |engine| engine.set_mcp_eager(&id, on),
                                        |_, _, _| {},
                                    );
                                })),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_xs().child("Start with every session"))
                                .child(div().text_xs().text_color(muted).child(
                                    "Agents otherwise start it when they first use one of its \
                                     tools. Turn this on for a server that watches files or \
                                     opens a port.",
                                )),
                        )
                });
                let sign_in = self.render_mcp_sign_in_row(server, look, cx);
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_3()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(server.name.clone()))
                            .children(server.project.as_ref().map(|only| {
                                let project = self.projects.iter().find(|p| p.id.as_str() == only);
                                let name = project.map_or("a removed project", |p| &p.name);
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!("Only in {name}"))
                            }))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(look.mono.clone())
                                    .text_color(muted)
                                    .truncate()
                                    .child(summary(server)),
                            )
                            .when(hidden > 0, |col| {
                                col.child(div().text_xs().text_color(muted).child(format!(
                                    "{hidden} {}",
                                    if server.url.is_empty() {
                                        "env var(s)"
                                    } else {
                                        "header(s)"
                                    }
                                )))
                            })
                            .children(startup)
                            .children(sign_in),
                    )
                    .child(
                        Switch::new(SharedString::from(format!("mcp-on-{id}")))
                            .accessibility_label(format!("Enable {}", server.name))
                            .checked(server.enabled)
                            .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                let on = *checked;
                                let id = toggle_id.clone();
                                this.change_mcp(
                                    window,
                                    cx,
                                    move |engine| engine.set_mcp_enabled(&id, on),
                                    |_, _, _| {},
                                );
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("mcp-rm-{id}")))
                            .accessibility_label(format!("Remove {}", server.name))
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let id = id.clone();
                                this.change_mcp(
                                    window,
                                    cx,
                                    move |engine| engine.remove_mcp_server(&id),
                                    |_, _, _| {},
                                );
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        let toggle = Button::new("toggle-add-mcp")
            .ghost()
            .small()
            .icon(if self.show_add_mcp {
                IconName::Close
            } else {
                IconName::Plus
            })
            .label(if self.show_add_mcp {
                "Cancel"
            } else {
                "Add server"
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.show_add_mcp = !this.show_add_mcp;
                if !this.show_add_mcp {
                    this.reset_mcp_form(window, cx);
                }
                cx.notify();
            }))
            .into_any_element();
        let list = if rows.is_empty() {
            div()
                .p_4()
                .rounded(look.radius)
                .border_1()
                .border_color(look.border)
                .bg(look.surface)
                .text_xs()
                .text_color(muted)
                .child("No MCP servers yet. Add a server to make its tools available to compatible agents.")
                .into_any_element()
        } else {
            card(look, rows)
        };
        let body = v_flex()
            .gap_2()
            .child(list)
            .when(self.show_add_mcp, |col| {
                col.child(self.render_mcp_form(look, cx))
            })
            .child(self.render_found_mcp(look, cx))
            .children(self.render_skills(look, cx))
            .into_any_element();
        section_with_action(look, Group::Mcp.title(), Some(toggle), body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, size};

    #[gpui_kit::test]
    fn a_url_server_is_saved_from_the_form(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = perihelion_engine::Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(1000.), px(720.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |this, cx| {
                let found = McpServerConfig {
                    name: "Web".into(),
                    url: "https://example.test/mcp".into(),
                    headers: vec![perihelion_engine::EnvVar {
                        name: "Authorization".into(),
                        value: "Bearer typed".into(),
                        sensitive: true,
                        ..Default::default()
                    }],
                    ..McpServerConfig::default()
                };
                this.fill_mcp_form(&found, window, cx);
                for (input, text) in this.mcp.oauth.iter().zip(["mine", "typed-secret"]) {
                    input.update(cx, |s, cx| s.set_value(text, window, cx));
                }
                this.add_mcp_server(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, app| {
            let this = view.read(app);
            assert_eq!(this.notice, None);
            assert!(!this.show_add_mcp);
            let server = &this.settings.mcp_servers[0];
            assert_eq!((server.id.as_str(), server.sse), ("mcp-web", false));
            assert_eq!(server.headers[0].value, "");
            assert_eq!(engine.mcp_launch().servers[0].headers[0].1, "Bearer typed");
            // The user's own OAuth client; its secret stays out of the settings.
            let oauth = server.oauth.as_ref().unwrap();
            assert_eq!(oauth.client_id, "mine");
            assert_eq!(oauth.client_secret[0].value, "");
        })
        .unwrap();
    }
}
