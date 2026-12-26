//! Project-local preferences. These controls never start an agent or a shell.

use super::*;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use perihelion_engine::McpServerConfig;
use perihelion_engine::{InheritedDefaults, ProjectChatDefault, ProjectDefaults, ProjectShell};
use std::path::PathBuf;

/// What the project's sessions can be given, before its own switches.
#[derive(Default)]
pub(super) struct ProjectTools {
    pub(super) servers: Vec<McpServerConfig>,
    pub(super) skills: Vec<String>,
    /// Those Settings switches off for every project.
    pub(super) skills_off: Vec<String>,
}

pub(super) struct Editor {
    pub(super) owner: WeakEntity<Workspace>,
    pub(super) project: Project,
    saved: ProjectDefaults,
    pub(super) draft: ProjectDefaults,
    pub(super) error: Option<String>,
    /// Who manages this Mac, with the fields their policy lets no project answer.
    pub(super) managed: Option<(String, Vec<&'static str>)>,
    /// What the project inherits, read off the UI thread once.
    pub(super) inherited: Option<InheritedDefaults>,
    /// The project's MCP servers and skills, read with `inherited`.
    pub(super) tools: ProjectTools,
    /// More skills than fit were asked for.
    pub(super) all_skills: bool,
    /// The repository's `gh` login choice, when there is one to make; read off the UI thread.
    pub(super) github: Option<perihelion_engine::GithubProjectAccount>,
    guide: Entity<TextareaState>,
    _guide: Subscription,
    name: Entity<InputState>,
    _named: Subscription,
}

impl Editor {
    /// `row`, or who fixed `field` where a policy did.
    pub(super) fn unless_fixed(
        &self,
        field: &str,
        title: &'static str,
        row: impl IntoElement,
    ) -> AnyElement {
        match &self.managed {
            Some((by, fields)) if fields.contains(&field) => v_flex()
                .gap_1()
                .child(div().text_sm().font_medium().child(title))
                .child(
                    div()
                        .text_xs()
                        .child(format!("Managed by {by}. This project follows Settings.")),
                )
                .into_any_element(),
            _ => row.into_any_element(),
        }
    }

    /// Saved on leaving the field or Enter, as T3 Code does, apart from the defaults.
    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.name.read(cx).value().trim().to_string();
        if typed == self.project.name {
            return;
        }
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let renamed = owner
            .read(cx)
            .engine
            .rename_project(&self.project.id, &typed);
        match renamed {
            Ok(()) => {
                self.project.name = typed;
                self.error = None;
                owner.update(cx, |ws, cx| {
                    ws.reload_projects();
                    cx.notify();
                });
            }
            Err(error) => {
                self.error = Some(error.to_string());
                // What was typed stays, to be put right.
                if typed.is_empty() {
                    let was = self.project.name.clone();
                    self.name
                        .update(cx, |name, cx| name.set_value(was, window, cx));
                }
            }
        }
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let ws = owner.read(cx);
        if self.draft.chat != self.saved.chat
            && let Some(default) = &self.draft.chat
        {
            let Some(choice) = ws.verified_project_profiles().find(|choice| {
                choice.provider == default.provider
                    && choice.account_id() == Some(default.account_id.as_str())
            }) else {
                self.error = Some("This named account is no longer signed in. Choose another account or inherit global settings.".into());
                cx.notify();
                return;
            };
            if default.model.as_ref().is_some_and(|id| {
                !ws.project_models(choice)
                    .iter()
                    .any(|(model, _)| model == id)
            }) {
                self.error = Some("That model is no longer listed for this account. Choose another model or use the account default.".into());
                cx.notify();
                return;
            }
        }
        match ws
            .engine
            .save_project_defaults(&self.project.id, &self.draft)
        {
            Ok(()) => {
                window.close_dialog(cx);
                owner.update(cx, |ws, cx| {
                    ws.reload_off_providers();
                    cx.notify();
                });
            }
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
            }
        }
    }
}

impl Workspace {
    /// The one filter for agents the open project turned off: every list of
    /// agents to pick from goes through it.
    pub(super) fn off_here(&self, agent: &AgentChoice) -> bool {
        self.off_providers.contains(&agent.provider)
            || !self.engine.policy_allows_provider(&agent.provider)
    }

    /// The composer's agents as a chat of `project` may use them. The list
    /// itself holds what the open project turned on, so a chat that need not
    /// be the open one asks here.
    pub(super) fn agents_for(&self, project: &ProjectId) -> Vec<AgentChoice> {
        self.engine.agents_for(project, self.agents.clone())
    }

    /// The agents Settings turns off and the open project turns on.
    pub(super) fn turn_on_for_project(&self, agents: &mut [AgentChoice]) {
        for agent in agents {
            if !agent.enabled
                && self.project_agents.contains(&agent.provider)
                && self.engine.policy_allows_provider(&agent.provider)
            {
                agent.enabled = true;
                agent.available = perihelion_acp::is_available(&agent.launch);
            }
        }
    }

    /// Takes the agents `project` turns on for itself, and lets go of those
    /// of the project left.
    pub(super) fn sync_project_agents(&mut self, project: &ProjectId) {
        let on = self.engine.project_agents_on(project);
        if on != self.project_agents {
            self.project_agents = on;
            self.set_agents(self.engine.workspace_agents());
        }
    }

    pub(super) fn reload_off_providers(&mut self) {
        self.off_providers = self
            .open
            .as_ref()
            .and_then(|open| self.engine.providers_off(&open.project.id).ok())
            .unwrap_or_default();
    }

    /// Use only existing exact Codex/Claude evidence. No provider process
    /// or auth probe is started by opening or saving Project defaults.
    pub(super) fn verified_project_profiles(&self) -> impl Iterator<Item = &AgentChoice> {
        self.agents.iter().filter(|choice| {
            choice.available
                && !choice.needs_account
                && !choice.offline
                && choice.account_id().is_some_and(|id| {
                    self.engine
                        .supported_account_last_verified(&choice.provider, id)
                        .unwrap_or(false)
                })
                && self.engine.validated_account_launch(choice).is_ok()
        })
    }

    pub(super) fn project_default_is_available(&self, default: &ProjectChatDefault) -> bool {
        self.verified_project_profiles().any(|choice| {
            !self.off_here(choice)
                && choice.provider == default.provider
                && choice.account_id() == Some(default.account_id.as_str())
                && default.model.as_ref().is_none_or(|model| {
                    self.project_models(choice)
                        .iter()
                        .any(|(id, _)| id == model)
                })
        })
    }

    /// Recheck a still-unused project default if the cached account or model
    /// changes while the chat is open. An explicit different selection and
    /// established sessions retain their normal behavior.
    pub(super) fn active_project_default_is_available(&self) -> bool {
        let Some(open) = &self.open else {
            return true;
        };
        if open.thread.active_session_id.is_some() || !open.items.is_empty() {
            return true;
        }
        let (Ok(Some(default)), Some(choice)) = (
            self.engine.new_chat_project_default(&open.thread.id),
            self.agents.get(self.agent_ix),
        ) else {
            return true;
        };
        choice.provider != default.provider
            || choice.account_id() != Some(default.account_id.as_str())
            || self.selected_model != default.model
            || self.project_default_is_available(&default)
    }

    pub(super) fn open_project_defaults(
        &mut self,
        project: &Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = match self.engine.project_defaults(&project.id) {
            Ok(defaults) => defaults,
            Err(error) => {
                self.fail("Couldn't read project defaults", error);
                cx.notify();
                return;
            }
        };
        let project = project.clone();
        let owner = cx.entity().downgrade();
        let editor = cx.new(|cx| {
            let guide = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 5)
                    .placeholder("Use Settings")
            });
            if let Some(text) = &saved.review_guide_instructions {
                guide.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
            }
            let typed = cx.subscribe(&guide, |this: &mut Editor, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    this.draft.review_guide_instructions =
                        (!text.trim().is_empty()).then_some(text);
                    cx.notify();
                }
            });
            let name = cx.new(|cx| InputState::new(window, cx));
            name.update(cx, |name, cx| {
                name.set_value(project.name.clone(), window, cx)
            });
            let named =
                cx.subscribe_in(&name, window, |this: &mut Editor, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        this.rename(window, cx);
                    }
                });
            Editor {
                name,
                _named: named,
                owner,
                project,
                draft: saved.clone(),
                saved,
                error: None,
                managed: self.engine.managed_policy().map(|policy| {
                    let by = policy.organization().to_owned();
                    (by, self.engine.locked_overrides())
                }),
                inherited: None,
                tools: ProjectTools::default(),
                all_skills: false,
                github: None,
                guide,
                _guide: typed,
            }
        });
        let engine = self.engine.clone();
        let id = editor.read(cx).project.id.clone();
        let path = editor.read(cx).project.root_path.clone();
        let root = PathBuf::from(&path);
        editor.update(cx, |_, cx| {
            // Tests set it themselves: they must not reach the user's `gh`.
            if !cfg!(test) {
                let engine = engine.clone();
                cx.spawn(async move |editor, cx| {
                    let account = cx
                        .background_spawn(async move { engine.github_project_account(&path) })
                        .await;
                    let _ = editor.update(cx, |editor, cx| {
                        editor.github = account;
                        cx.notify();
                    });
                })
                .detach();
            }
            cx.spawn(async move |editor, cx| {
                let (inherited, tools) = cx
                    .background_spawn(async move {
                        let tools = ProjectTools {
                            servers: engine.mcp_project_servers(&id),
                            skills: engine.skill_names(Some(&root)),
                            skills_off: engine.disabled_skills(None),
                        };
                        (engine.inherited_defaults(&id), tools)
                    })
                    .await;
                let _ = editor.update(cx, |editor, cx| {
                    editor.tools = tools;
                    match inherited {
                        Ok(inherited) => editor.inherited = Some(inherited),
                        Err(error) => editor.error = Some(error.to_string()),
                    }
                    cx.notify();
                });
            })
            .detach();
        });
        crate::dialogs::form(window, cx, move |form, _, cx| {
            form.title("Project defaults")
                .description("Account, model and permissions apply only to newly created chats. Shell applies only to new terminal tabs. Worktree choices apply to new threads.")
                .child(editor.clone())
                .footer(editor.update(cx, |editor, cx| editor.buttons(cx)))
        });
    }
}

fn account_label(choice: &AgentChoice) -> String {
    let Some(account) = &choice.account else {
        return choice.label.clone();
    };
    let suffix = format!(" ({})", account.label);
    if choice.label.ends_with(&suffix) {
        choice.label.clone()
    } else {
        format!("{}{suffix}", choice.label)
    }
}

impl Editor {
    fn buttons(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        h_flex()
            .w_full()
            .flex_wrap()
            .justify_end()
            .gap_2()
            .children(crate::dialogs::form_error(self.error.clone(), cx))
            .child(
                Button::new("cancel-project-defaults")
                    .outline()
                    .label("Cancel")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("save-project-defaults")
                    .primary()
                    .label("Save defaults")
                    .disabled(self.saved == self.draft)
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(owner) = self.owner.upgrade() else {
            return div().into_any_element();
        };
        let ws = owner.read(cx);
        let (cleanup, agents) = (ws.settings.cleanup, ws.agents.clone());
        let accounts: Vec<_> = ws
            .verified_project_profiles()
            .filter(|c| !self.draft.disabled_providers.contains(&c.provider))
            .cloned()
            .collect();
        let selected = self.draft.chat.as_ref().and_then(|d| {
            accounts
                .iter()
                .find(|c| c.provider == d.provider && c.account_id() == Some(d.account_id.as_str()))
        });
        let selected_account_label = match (&self.draft.chat, selected) {
            (None, _) => "Use global account and model".into(),
            (Some(_), None) => "Saved account unavailable".into(),
            (_, Some(c)) => account_label(c),
        };
        let global_label = ws
            .settings
            .default_provider_id
            .as_ref()
            .and_then(|scope| {
                ws.agents
                    .iter()
                    .find(|c| c.provider_scope() == *scope)
                    .map(account_label)
            })
            .unwrap_or_else(|| "App default".into());
        let global_model = ws
            .settings
            .default_model_id
            .as_deref()
            .map(model_label)
            .unwrap_or_else(|| "Account default".into());
        let can_pick_model = selected.is_some();
        let models = selected.map(|c| ws.project_models(c)).unwrap_or_default();
        let model_label = match self.draft.chat.as_ref().and_then(|d| d.model.as_ref()) {
            Some(id) => models
                .iter()
                .find(|(model, _)| model == id)
                .map(|(_, label)| label.clone())
                .unwrap_or_else(|| "Saved model unavailable".into()),
            None if self.draft.chat.is_some() => "Use the account's default model".into(),
            None => "Use global model".into(),
        };
        let shell_label = self
            .draft
            .shell
            .map(ProjectShell::label)
            .unwrap_or("Use system login shell");
        let mode_label = self.draft.runtime_mode.map_or_else(
            || format!("Use Settings ({})", ws.settings.runtime_mode.label()),
            |mode| mode.label().to_owned(),
        );
        let browser_label = |access: bool| if access { "On" } else { "Off" };
        let access_label = self.draft.agent_browser_access.map_or_else(
            || {
                format!(
                    "Use Settings ({})",
                    browser_label(ws.settings.agent_browser_access)
                )
            },
            |access| browser_label(access).to_owned(),
        );
        let access_owner = cx.entity().downgrade();
        let (mode_owner, account_owner, model_owner, shell_owner) = (
            cx.entity().downgrade(),
            cx.entity().downgrade(),
            cx.entity().downgrade(),
            cx.entity().downgrade(),
        );
        let muted = cx.theme().muted_foreground;
        let github = self
            .github
            .as_ref()
            .map(|account| super::project_github::row(account, cx.entity().downgrade(), muted));
        let options = v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_sm().font_medium().child("Name"))
                    .child(
                        div()
                            .id("project-title-field")
                            .child(Input::new(&self.name).aria_label("Project name")),
                    ),
            )
            .child(self.unless_fixed("chat", "Account", v_flex().gap_1()
                .child(div().text_sm().font_medium().child("Account"))
                .child(div().text_xs().text_color(muted)
                    .child(format!("Global: {global_label} · {global_model}")))
                .child(Button::new("project-defaults-account").outline().label(selected_account_label)
                    .accessibility_label("Project account")
                    .icon(IconName::ChevronDown)
                    .dropdown_menu(move |menu, _, _| {
                        let inherit = account_owner.clone();
                        let menu = menu.scrollable(true).item(PopupMenuItem::new("Use global account and model")
                            .on_click(move |_, _, cx| {
                                let _ = inherit.update(cx, |editor, cx| {
                                    editor.draft.chat = None;
                                    editor.error = None;
                                    cx.notify();
                                });
                            }));
                        accounts.iter().fold(menu, |menu, choice| {
                            let Some(account_id) = choice.account_id() else { return menu };
                            let update = account_owner.clone();
                            let provider = choice.provider.clone();
                            let account_id = account_id.to_owned();
                            menu.item(PopupMenuItem::new(account_label(choice)).on_click(move |_, _, cx| {
                                let _ = update.update(cx, |editor, cx| {
                                    if !editor.draft.chat.as_ref().is_some_and(|d| d.provider == provider && d.account_id == account_id) {
                                        editor.draft.chat = Some(ProjectChatDefault {
                                            provider: provider.clone(),
                                            account_id: account_id.clone(),
                                            model: None,
                                        });
                                    }
                                    editor.error = None;
                                    cx.notify();
                                });
                            }))
                        })
                    }))))
            .child(self.unless_fixed("chat", "Model", v_flex().gap_1()
                .child(div().text_sm().font_medium().child("Model"))
                .child(Button::new("project-defaults-model").outline().label(model_label)
                    .accessibility_label("Project model")
                    .icon(IconName::ChevronDown)
                    .disabled(!can_pick_model)
                    .dropdown_menu(move |menu, _, _| {
                        let default = model_owner.clone();
                        let menu = menu.scrollable(true).item(PopupMenuItem::new("Use the account's default model")
                            .on_click(move |_, _, cx| {
                                let _ = default.update(cx, |editor, cx| {
                                    if let Some(chat) = &mut editor.draft.chat {
                                        chat.model = None;
                                    }
                                    editor.error = None;
                                    cx.notify();
                                });
                            }));
                        models.iter().fold(menu, |menu, (id, label)| {
                            let id = id.clone();
                            let update = model_owner.clone();
                            menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, _, cx| {
                                let _ = update.update(cx, |editor, cx| {
                                    if let Some(chat) = &mut editor.draft.chat {
                                        chat.model = Some(id.clone());
                                    }
                                    editor.error = None;
                                    cx.notify();
                                });
                            }))
                        })
                    }))))
            .child(self.unless_fixed("runtime_mode", "Permissions", v_flex().gap_1()
                .child(div().text_sm().font_medium().child("Permissions"))
                .child(Button::new("project-defaults-permissions").outline().label(mode_label)
                    .accessibility_label("Project permissions")
                    .icon(IconName::ChevronDown)
                    .dropdown_menu(move |menu, _, _| {
                        std::iter::once(None)
                            .chain(RuntimeMode::ALL.iter().copied().map(Some))
                            .fold(menu, |menu, mode| {
                                let update = mode_owner.clone();
                                menu.item(PopupMenuItem::new(mode.map_or("Use Settings", RuntimeMode::label))
                                    .on_click(move |_, _, cx| {
                                        let _ = update.update(cx, |editor, cx| {
                                            editor.draft.runtime_mode = mode;
                                            editor.error = None;
                                            cx.notify();
                                        });
                                    }))
                            })
                    }))))
            .child(self.unless_fixed("shell", "Interactive terminal shell", v_flex().gap_1()
                .child(div().text_sm().font_medium().child("Interactive terminal shell"))
                .child(Button::new("project-defaults-shell").outline().label(shell_label)
                    .accessibility_label("Project terminal shell")
                    .icon(IconName::ChevronDown)
                    .dropdown_menu(move |menu, _, _| {
                        std::iter::once(None)
                            .chain(ProjectShell::CHOICES.into_iter().filter(|shell| shell.available()).map(Some))
                            .fold(menu, |menu, shell| {
                                let update = shell_owner.clone();
                                menu.item(PopupMenuItem::new(shell.map(ProjectShell::label).unwrap_or("Use system login shell"))
                                    .on_click(move |_, _, cx| {
                                        let _ = update.update(cx, |editor, cx| {
                                            editor.draft.shell = shell;
                                            editor.error = None;
                                            cx.notify();
                                        });
                                    }))
                            })
                    }))))
            .when(ws.settings.review_guides, |el| {
                el.child(self.unless_fixed("review_guide_instructions", "Review guide instructions", v_flex().gap_1()
                    .child(div().text_sm().font_medium().child("Review guide instructions"))
                    .child(div().text_xs().text_color(muted)
                        .child("Used for this project's guides instead of the ones in Settings."))
                    .child(Textarea::new(&self.guide))))
            })
            .children(self.override_rows(cleanup, &agents, cx))
            .children(github)
            .child(self.unless_fixed("agent_browser_access", "Agent browser access", v_flex().gap_1()
                .child(div().text_sm().font_medium().child("Agent browser access"))
                .child(div().text_xs().text_color(muted)
                    .child("Allow agents in this project to use the shared browser. Applies when the agent session next starts."))
                .child(Button::new("project-defaults-browser").outline().label(access_label)
                    .accessibility_label("Project agent browser access")
                    .icon(IconName::ChevronDown)
                    .dropdown_menu(move |menu, _, _| {
                        [(None, "Use Settings"), (Some(true), "On"), (Some(false), "Off")]
                            .into_iter()
                            .fold(menu, |menu, (access, label)| {
                                let update = access_owner.clone();
                                menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                    let _ = update.update(cx, |editor, cx| {
                                        editor.draft.agent_browser_access = access;
                                        editor.error = None;
                                        cx.notify();
                                    });
                                }))
                            })
                    }))))
            .children(self.tool_rows(cx));

        options.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, size, test::TestWindowExt as _};
    use perihelion_acp::ModelOption;

    use crate::settings_view::choose_menu_item;

    #[gpui_kit::test]
    fn a_project_that_turns_an_agent_on_offers_it_until_another_is_open(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (view, window, _ids, _dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, _, app| {
            view.update(app, |ws, _| {
                let project = ws.open.as_ref().unwrap().project.id.clone();
                ws.engine.set_instance_enabled("codex", false).unwrap();
                ws.engine
                    .set_project_agent(&project, "codex", true)
                    .unwrap();
                let codex = |ws: &Workspace| {
                    (ws.agents.iter())
                        .find(|agent| agent.provider == "codex")
                        .is_some_and(|agent| agent.enabled)
                };
                ws.reload_agents();
                assert!(codex(ws));
                ws.sync_project_agents(&ProjectId::generate());
                assert!(!codex(ws));
                // A chat of another project: an agent on there is found while
                // this list does not have it, and one on here stays here.
                let folder = tempfile::tempdir().unwrap();
                let other = ws.engine.add_project(folder.path()).unwrap().id;
                let mine = ws
                    .engine
                    .add_custom_provider(perihelion_engine::CustomProviderConfig {
                        id: String::new(),
                        label: "Mine".into(),
                        program: "/bin/sh".into(),
                        args: Vec::new(),
                        env: Vec::new(),
                        default_model: "m".into(),
                        enabled: false,
                        registry: None,
                    })
                    .unwrap();
                ws.engine.set_project_agent(&other, &mine, true).unwrap();
                ws.reload_agents();
                let hint = || Some((mine.clone(), String::new()));
                assert!(ws.agent_for(&other, hint()).is_some());
                assert!(ws.agent_named(&other, "Mine").is_some());
                assert!(ws.agent_for(&project, hint()).is_none());
                ws.sync_project_agents(&other);
                assert!(ws.agent_for(&other, hint()).is_some());
                assert!(ws.agent_for(&project, hint()).is_none());
                assert!(ws.agent_named(&project, "Mine").is_none());
            });
        })
        .unwrap();
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_provider_a_policy_refuses_is_not_offered(cx: &mut gpui_kit::TestAppContext) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let (view, window, _ids, _dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("policy.json");
        std::fs::write(
            &path,
            r#"{"schemaVersion":1,"organization":"Example Corp",
                "limits":{"providers":{"allowedDrivers":["claudeAgent"]}}}"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let owner = std::fs::metadata(&path).unwrap().uid();
        cx.update_window(window, |_, _, app| {
            view.update(app, |ws, _| {
                let project = ws.open.as_ref().unwrap().project.id.clone();
                ws.engine.set_instance_enabled("codex", false).unwrap();
                ws.engine
                    .set_project_agent(&project, "codex", true)
                    .unwrap();
                ws.engine.load_managed_policy(&path, owner).unwrap();
                ws.reload_agents();
                let ix = (ws.agents.iter())
                    .position(|agent| agent.provider == "codex")
                    .unwrap();
                assert!(!ws.agents[ix].enabled);
                assert!(ws.off_here(&ws.agents[ix]));
                // Not even as the chat's own pick.
                ws.agent_ix = ix;
                assert!(!ws.pickable_agents().contains(&ix));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_project_dialog_renames_on_enter_and_refuses_an_empty_name(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use std::{cell::RefCell, rc::Rc};
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        cx.update(gpui_kit::init);
        let editor = Rc::new(RefCell::new(None));
        let made = editor.clone();
        cx.update(|app| {
            app.observe_new(move |_: &mut Editor, _, cx| {
                *made.borrow_mut() = Some(cx.entity());
            })
            .detach();
        });
        let mut workspace = None;
        let for_window = engine.clone();
        let frame = cx.open_window(size(px(1160.), px(700.)), |window, app| {
            let view = app.new(|cx| Workspace::new(for_window, data.path().into(), window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            workspace.update(app, |ws, cx| ws.open_project_defaults(&project, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let editor = editor.borrow().clone().unwrap();
        let long = "n".repeat(121);
        for (typed, shown) in [
            ("Storefront", "Storefront"),
            ("", "Storefront"),
            (&long, &long),
        ] {
            cx.update_window(frame.into(), |_, window, app| {
                window.render_frame(app);
                let name = editor.read(app).name.clone();
                name.update(app, |name, cx| name.focus(window, cx));
                window.render_frame(app);
                window.press("cmd-a", app);
                window.press("backspace", app);
                window.input(typed, app);
                window.press("enter", app);
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(
                engine.projects().unwrap()[0].name,
                "Storefront",
                "{typed:?}"
            );
            let name = cx.update(|app| editor.read(app).name.read(app).value());
            assert_eq!(name, shown);
            // Enter in a field never closes the form over what else was chosen.
            let open =
                cx.update_window(frame.into(), |_, window, app| window.has_active_dialog(app));
            assert!(open.unwrap(), "{typed:?}");
        }
    }

    #[gpui_kit::test]
    fn project_menu_saves_a_scoped_default_without_starting_an_agent_or_shell(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let another = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let other_project = engine.add_project(another.path()).unwrap();
        let historical = engine
            .create_thread(&project.id, "Earlier chat", Isolation::ProjectRoot)
            .unwrap();
        let a = engine
            .add_provider_account("codex", "Verified fixture")
            .unwrap();
        let b = engine
            .add_provider_account("codex", "Unverified fixture")
            .unwrap();
        engine
            .record_supported_account_status("codex", &a.id, true)
            .unwrap();
        let empty_catalog = serde_json::to_string(&SessionConfig::default()).unwrap();
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &empty_catalog,
                )
                .unwrap();
        }
        let mut settings = engine.settings().unwrap();
        settings.project_folders = true;
        engine.save_settings(&settings).unwrap();
        let default_scope = perihelion_core::provider_scope("codex", Some(&a.id));
        let mut workspace = None;
        cx.update(gpui_kit::init);
        let for_window = engine.clone();
        let frame = cx.open_window(size(px(1160.), px(700.)), |window, app| {
            let view = app.new(|cx| Workspace::new(for_window, data.path().into(), window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        let folder = SharedString::from(format!("project-toggle-{}", project.id));
        cx.update_window(frame.into(), |_, window, app| {
            workspace.update(app, |ws, cx| {
                let catalog = SessionConfig {
                    available_models: vec![ModelOption {
                        id: "mock-verified-model".into(),
                        name: "Verified model fixture".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                ws.agents
                    .iter_mut()
                    .filter(|p| p.provider == "codex")
                    .for_each(|p| {
                        p.available = true;
                    });
                ws.known_configs
                    .insert(format!("catalog:{default_scope}"), catalog);
                assert!(
                    ws.verified_project_profiles()
                        .all(|choice| choice.account_id() != Some(b.id.as_str()))
                );
                cx.notify();
            });
            window.render_frame(app);
            window.right_click(folder, app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            choose_menu_item(window, "Project settings", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.find("project-defaults-shell").visible());
            assert_eq!(window.find("project-defaults-model").disabled(), Some(true));
            window.click("project-defaults-account", app);
            choose_menu_item(window, "Codex (Verified fixture)", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            assert_ne!(window.find("project-defaults-model").disabled(), Some(true));
            window.click("project-defaults-model", app);
            choose_menu_item(window, "Verified model fixture", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            window.click("project-defaults-shell", app);
            choose_menu_item(window, "POSIX sh", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            let down = gpui_kit::point(px(0.), px(-220.));
            window.scroll(
                "project-defaults-shell",
                gpui_kit::ScrollDelta::Pixels(down),
                app,
            );
            window.render_frame(app);
            window.click("project-new-threads", app);
            choose_menu_item(window, "Local checkout", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            let save = window.find("save-project-defaults").bounds();
            assert!(save.bottom() < window.find("surface").bounds().bottom());
            window.click("save-project-defaults", app);
            assert!(!window.has_active_dialog(app));
            let ws = workspace.read(app);
            assert!(ws.live.is_empty());
            assert!(ws.terminals.is_empty());
        })
        .unwrap();
        let defaults = engine.project_defaults(&project.id).unwrap();
        assert_eq!(defaults.new_worktree, Some(false));
        assert_eq!(defaults.shell, Some(ProjectShell::Sh));
        assert_eq!(defaults.chat.as_ref().unwrap().scope(), default_scope);
        assert_eq!(
            defaults.chat.as_ref().unwrap().model.as_deref(),
            Some("mock-verified-model")
        );
        assert_eq!(
            engine.project_defaults(&other_project.id).unwrap(),
            ProjectDefaults::default()
        );
        assert_eq!(
            engine.new_chat_project_default(&historical.id).unwrap(),
            None
        );
        assert_eq!(engine.settings().unwrap().default_provider_id, None);

        let new_chat = engine
            .create_thread(&project.id, "Newly created", Isolation::ProjectRoot)
            .unwrap();
        let inherited = engine
            .create_thread(&other_project.id, "Inherits global", Isolation::ProjectRoot)
            .unwrap();
        let stale_model = engine
            .create_thread(&project.id, "Catalog refreshed", Isolation::ProjectRoot)
            .unwrap();
        let stale_account = engine
            .create_thread(&project.id, "Signed-out account", Isolation::ProjectRoot)
            .unwrap();
        for chat in [&new_chat, &inherited, &stale_model, &stale_account] {
            engine.snapshot_new_chat_project_default(chat).unwrap();
        }

        #[cfg(unix)]
        let sent_chat = engine
            .create_thread(
                &project.id,
                "Scoped attachment chat",
                Isolation::ProjectRoot,
            )
            .unwrap();
        #[cfg(unix)]
        engine
            .snapshot_new_chat_project_default(&sent_chat)
            .unwrap();

        cx.update_window(frame.into(), |_, window, app| {
            workspace.update(app, |ws, cx| {
                let no_send =
                    |ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
                        assert!(ws.blocked_named_scope.is_some());
                        assert!(ws.agents.get(ws.agent_ix).is_none(), "no substitute login");
                        assert!(ws.selected_model.is_none());
                        assert!(!ws.start_turn("must not send".to_owned(), Vec::new(), window, cx));
                        assert!(!ws.ask_side_question("must not send from side".into(), cx));
                        assert!(
                            ws.agent_for(&project.id, None).is_none(),
                            "no implicit agent"
                        );
                        assert!(ws.live.is_empty() && ws.side_chats.is_empty());
                        assert!(ws.probing_models.is_empty() && ws.terminals.is_empty());
                    };
                ws.open_thread(&new_chat.id, window, cx);
                assert_eq!(ws.agents[ws.agent_ix].provider_scope(), default_scope);
                assert_eq!(ws.selected_model.as_deref(), Some("mock-verified-model"));
                assert!(ws.blocked_named_scope.is_none());
                assert!(ws.live.is_empty() && ws.probing_models.is_empty());

                // It can also go stale while this new chat is already open.
                let cached = ws
                    .known_configs
                    .remove(&format!("catalog:{default_scope}"))
                    .unwrap();
                assert!(!ws.start_turn("now unavailable".to_owned(), Vec::new(), window, cx));
                assert!(!ws.ask_side_question("now unavailable".into(), cx));
                assert!(ws.agent_for(&project.id, None).is_none());
                assert!(ws.live.is_empty() && ws.preparing.is_empty());
                assert!(engine.store().list_items(&new_chat.id).unwrap().is_empty());
                ws.known_configs
                    .insert(format!("catalog:{default_scope}"), cached);

                ws.open_thread(&inherited.id, window, cx);
                assert_ne!(
                    ws.agents
                        .get(ws.agent_ix)
                        .map(AgentChoice::provider_scope)
                        .as_deref(),
                    Some(default_scope.as_str())
                );
                assert!(ws.selected_model.is_none());

                #[cfg(unix)]
                {
                    use crate::attachment_preview::{SentPreview, read_sent_preview};
                    use perihelion_core::SentAttachments;

                    let name = "profile-scoped.txt";
                    ws.open_thread(&sent_chat.id, window, cx);
                    let checkout = ws.open.as_ref().unwrap().workdir.clone();
                    let other_checkout = another.path().canonicalize().unwrap();
                    let local = checkout.join(name);
                    std::fs::write(&local, b"left fixture").unwrap();
                    std::fs::write(other_checkout.join(name), b"right fixture").unwrap();
                    composer_attachments::add_attachment(
                        &mut ws.attached_files,
                        &mut ws.attachment_origins,
                        &local,
                        &checkout,
                        false,
                    );
                    ws.open_thread(&inherited.id, window, cx);
                    assert!(ws.current_draft(cx).files.is_empty());
                    ws.open_thread(&sent_chat.id, window, cx);
                    let draft = ws.current_draft(cx);
                    assert_eq!(draft.files, [name]);
                    let (files, more) =
                        composer_attachments::AttachmentSelection::from_draft(&draft)
                            .record(&checkout);
                    let choice =
                        ws.agents[ws.agent_ix].with_model(ws.selected_model.clone().unwrap());
                    // The stored planning path binds both scopes without starting a CLI.
                    let plan = engine
                        .begin_turn_with_context(
                            &sent_chat.id,
                            &choice,
                            "Attachment fixture",
                            false,
                            perihelion_engine::UserMessageContext::default()
                                .with_sent_attachments(files, more),
                        )
                        .unwrap();
                    engine.recorder(&plan).finish_if_needed();
                    assert_eq!(plan.session.provider_scope(), default_scope);
                    assert_eq!(plan.session.model, "mock-verified-model");
                    assert!(
                        !plan
                            .prompt_text
                            .contains(perihelion_core::SENT_ATTACHMENTS_DETAIL_KEY)
                    );
                    let sent = SentAttachments::from_item(&plan.user_item, &sent_chat.id).unwrap();
                    let locator = sent.entries[0].locator.as_ref().unwrap();
                    assert!(matches!(
                        read_sent_preview(locator, &checkout),
                        Ok(SentPreview::Rich(_))
                    ));
                    assert!(read_sent_preview(locator, &other_checkout).is_err());
                    let copied = engine
                        .store()
                        .copy_items_for_fork(&sent_chat.id, &plan.user_item.id, &inherited.id)
                        .unwrap();
                    assert!(copied.iter().any(|item| item.text == plan.user_item.text));
                    assert!(
                        copied
                            .iter()
                            .all(|item| SentAttachments::from_item(item, &inherited.id).is_none())
                    );
                    assert!(ws.live.is_empty() && ws.preparing.is_empty());
                }

                ws.known_configs.remove(&format!("catalog:{default_scope}"));
                ws.open_thread(&stale_model.id, window, cx);
                ws.reload_agents();
                no_send(ws, window, cx);

                engine.remove_provider_account("codex", &a.id).unwrap();
                engine
                    .record_supported_account_status("codex", &b.id, true)
                    .unwrap();
                ws.reload_agents();
                ws.open_thread(&stale_account.id, window, cx);
                assert_eq!(
                    ws.blocked_named_scope.as_deref(),
                    Some(default_scope.as_str())
                );
                no_send(ws, window, cx);
                for chat in [&stale_model, &stale_account] {
                    assert!(engine.store().list_runs(&chat.id).unwrap().is_empty());
                    assert!(engine.store().list_items(&chat.id).unwrap().is_empty());
                    assert_eq!(
                        engine.new_chat_project_default(&chat.id).unwrap(),
                        defaults.chat
                    );
                }
                assert_eq!(engine.project_defaults(&project.id).unwrap(), defaults);
                assert!(engine.settings().unwrap().default_provider_id.is_none());
            });
        })
        .unwrap();
    }

    /// The dialog of a project of its own, open in a window.
    fn open_editor(
        engine: &Engine,
        cx: &mut gpui_kit::TestAppContext,
    ) -> (gpui_kit::WindowHandle<Root>, Entity<Editor>) {
        use std::{cell::RefCell, rc::Rc};

        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        cx.update(gpui_kit::init);
        let editor = Rc::new(RefCell::new(None));
        let made = editor.clone();
        cx.update(|app| {
            app.observe_new(move |_: &mut Editor, _, cx| {
                *made.borrow_mut() = Some(cx.entity());
            })
            .detach();
        });
        let mut workspace = None;
        let for_window = engine.clone();
        let frame = cx.open_window(size(px(1160.), px(2000.)), |window, app| {
            let view = app.new(|cx| Workspace::new(for_window, data.path().into(), window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            workspace.update(app, |ws, cx| ws.open_project_defaults(&project, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let editor = editor.borrow().clone().unwrap();
        (frame, editor)
    }

    #[gpui_kit::test]
    fn a_login_picked_for_a_project_is_saved_for_its_repository(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let (frame, editor) = open_editor(&engine, cx);
        cx.update_window(frame.into(), |_, window, app| {
            editor.update(app, |editor, cx| {
                // A host nobody else's `gh` has, so the choice this test saves signs nothing in.
                editor.github = Some(perihelion_engine::GithubProjectAccount {
                    host: "project.github.test".into(),
                    repository: "acme/app".into(),
                    logins: vec!["work".into(), "bot".into()],
                    choice: None,
                    default: Some("work".into()),
                    variable: None,
                    saved: false,
                });
                cx.notify();
            });
            window.render_frame(app);
            window.click("project-github-account", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            choose_menu_item(window, "bot", app);
        })
        .unwrap();
        cx.run_until_parked();
        let settings = engine.settings().unwrap();
        let chosen = &settings.github_logins["project.github.test"];
        assert_eq!(chosen.repositories["acme/app"], "bot");
    }

    #[gpui_kit::test]
    fn hundreds_of_skills_wait_behind_one_button(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let (_, editor) = open_editor(&engine, cx);
        let mut rows = |count: usize, all: bool| {
            editor.update(cx, |editor, cx| {
                editor.tools.skills = (0..count).map(|n| format!("skill {n}")).collect();
                editor.all_skills = all;
                editor.tool_rows(cx).len()
            })
        };
        // A heading and a note stand above the rows.
        assert_eq!(rows(0, false), 0);
        assert_eq!(rows(12, false), 2 + 12);
        assert_eq!(rows(300, false), 2 + 1);
        assert_eq!(rows(300, true), 2 + 300);
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_locked_value_has_no_control_in_a_projects_settings(cx: &mut gpui_kit::TestAppContext) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let path = data.path().join("policy.json");
        std::fs::write(
            &path,
            r#"{"schemaVersion":1,"organization":"Example Corp",
                "settings":{"new_thread_worktree":{"value":false,"locked":true}}}"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let owner = std::fs::metadata(&path).unwrap().uid();
        engine.load_managed_policy(&path, owner).unwrap();
        let (frame, _) = open_editor(&engine, cx);
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("project-from-remote").is_some());
            assert!(window.try_find("project-new-threads").is_none());
        })
        .unwrap();
    }
}
