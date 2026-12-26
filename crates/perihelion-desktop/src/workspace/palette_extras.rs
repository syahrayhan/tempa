//! Palette commands of their own file: prompt links, grouping the sidebar by
//! project and the theme editor; and what a link's new chat asks for.

use std::cmp::Reverse;
use std::path::PathBuf;

use gpui_kit::ClipboardItem;
use perihelion_engine::{LinkWants, LinkedPrompt, new_chat_link, repo_link_name};
use perihelion_git::{RepoId, origin_repo};

use super::*;

/// What the new chat of a link is given.
#[derive(Clone, Debug, Default)]
pub(super) struct LinkAsk {
    pub(super) prompt: Option<LinkedPrompt>,
    pub(super) wants: LinkWants,
}

/// Whether `agent` is what a link calls `provider`.
fn called(agent: &AgentChoice, provider: &str) -> bool {
    agent.provider.eq_ignore_ascii_case(provider)
        || (agent.provider == "claude-code" && matches!(provider, "claude" | "claudeagent"))
}

impl Workspace {
    /// Copies a link that opens a new chat with what is in the composer;
    /// `with_context` adds the repository and the model.
    pub(super) fn copy_prompt_link(&mut self, with_context: bool, cx: &mut Context<Self>) {
        let prompt = self.current_draft(cx).text;
        if !with_context {
            return self.put_prompt_link(&prompt, &LinkWants::default(), "Prompt link copied.", cx);
        }
        let agent = self.agents.get(self.agent_ix);
        let model = (self.selected_model.clone())
            .or_else(|| agent.map(|agent| agent.model.clone()))
            .filter(|model| model != "default");
        let wants = LinkWants {
            repo: None,
            provider: agent.map(|agent| agent.provider.clone()),
            model,
        };
        let folder = (self.open.as_ref()).map(|open| PathBuf::from(&open.project.root_path));
        cx.spawn(async move |this, cx| {
            let repo = cx
                .background_spawn(async move { folder.and_then(|folder| origin_repo(&folder)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let said = match &repo {
                    Some(_) => "Prompt link copied.",
                    None => {
                        "Prompt link copied. It names no repository on a host Perihelion reads."
                    }
                };
                this.put_prompt_link(&prompt, &LinkWants { repo, ..wants }, said, cx);
            });
        })
        .detach();
    }

    fn put_prompt_link(
        &mut self,
        prompt: &str,
        wants: &LinkWants,
        said: &'static str,
        cx: &mut Context<Self>,
    ) {
        match new_chat_link(prompt, wants) {
            Some(link) => {
                cx.write_to_clipboard(ClipboardItem::new_string(link));
                self.notice = Some(said.into());
            }
            None => self.error_line("Write a prompt of at most 8,000 characters to link to."),
        }
        cx.notify();
    }

    /// A link's chat in the project that was last worked in among those of
    /// `repo`; without one, it asks about a chat without a project.
    pub(super) fn open_linked_repo(
        &mut self,
        repo: RepoId,
        ask: LinkAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut listed: Vec<_> = (self.projects.iter())
            .filter(|entry| !entry.scratch && !entry.meta.archived)
            .collect();
        listed.sort_by_key(|entry| Reverse(entry.threads.iter().map(|t| t.updated_at).max()));
        let folders: Vec<(ProjectId, PathBuf)> = listed
            .into_iter()
            .map(|entry| {
                let folder = PathBuf::from(&entry.project.root_path);
                (entry.project.id.clone(), folder)
            })
            .collect();
        let named = repo_link_name(&repo);
        cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    folders.into_iter().find_map(|(project, folder)| {
                        origin_repo(&folder)?.same(&repo).then_some(project)
                    })
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match found {
                    Some(project) => this.linked_chat(project, ask, window, cx),
                    None => this.ask_without_project(named, ask, window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_without_project(
        &mut self,
        repo: String,
        ask: LinkAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (owner, ask) = (owner.clone(), ask.clone());
            alert
                .title(format!("{repo} is not a project here"))
                .description(
                    "To work in it, clone it with Add project and open the link again. \
                     Or use the prompt in a chat without a project.",
                )
                .confirm()
                .ok_text("Use without project")
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        if let Some(project) = this.scratch_project() {
                            this.linked_chat(project, ask.clone(), window, cx);
                        }
                    });
                    true
                })
        });
    }

    /// Picks the provider and model a link names for the open chat, when they
    /// are set up here; says so when they are not.
    pub(super) fn take_link_wants(&mut self, wants: &LinkWants, cx: &mut Context<Self>) {
        if let Some(provider) = &wants.provider {
            let usable = |agent: &AgentChoice| {
                agent.available
                    && called(agent, provider)
                    && !self.off_providers.contains(&agent.provider)
            };
            // The provider's own sign-in before a named account.
            let ix = (self.agents.iter())
                .position(|agent| usable(agent) && agent.account_id().is_none())
                .or_else(|| self.agents.iter().position(usable));
            let Some(ix) = ix else {
                self.keep_line(
                    toasts::Kind::Warning,
                    format!("The link asks for {provider}, which is not set up here."),
                );
                return;
            };
            self.select_agent(ix, cx);
        }
        let Some(model) = &wants.model else { return };
        let found = self.model_choices().into_iter().find(|(id, label)| {
            id.eq_ignore_ascii_case(model) || label.eq_ignore_ascii_case(model)
        });
        match found {
            Some((id, _)) => {
                self.selected_model = Some(id);
                self.save_chat_pick();
            }
            None => self.keep_line(
                toasts::Kind::Warning,
                format!("The link asks for the model {model}, which is not offered here."),
            ),
        }
        cx.notify();
    }

    pub(super) fn toggle_thread_grouping(&mut self, cx: &mut Context<Self>) {
        let grouped = !self.settings.project_folders;
        // Only this one: Settings may have saved others since `self.settings` was read.
        match (self.engine).update_settings(|settings| settings.project_folders = grouped) {
            Ok(_) => self.settings.project_folders = grouped,
            Err(error) => self.fail("Couldn't save the setting", error),
        }
        cx.notify();
    }

    /// The theme editor on the look in use; open already, Settings closes and
    /// keeps what was not saved.
    pub(super) fn toggle_theme_editor(
        &mut self,
        _: &ToggleThemeEditor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.panel == Panel::Settings
            && (self.settings_view.as_ref())
                .is_some_and(|(view, _)| view.read(cx).theme_editor_open());
        if open {
            return self.close_settings(window, cx);
        }
        self.show_settings(false, window, cx);
        let dark = cx.theme().is_dark();
        if let Some((view, _)) = &self.settings_view {
            view.clone()
                .update(cx, |view, cx| view.open_theme_editor(dark, window, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn the_palette_s_commands_copy_links_group_chats_and_toggle_the_editor(
        cx: &mut TestAppContext,
    ) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.composer.update(cx, |state, cx| {
                    state.set_value("Fix the build", window, cx);
                });
                this.copy_prompt_link(false, cx);
                let copied = cx.read_from_clipboard().and_then(|item| item.text());
                assert_eq!(
                    copied.as_deref(),
                    Some("perihelion://new?prompt=Fix+the+build")
                );

                let grouped = this.settings.project_folders;
                // A page of Settings saved this behind the window's back.
                this.engine
                    .update_settings(|settings| settings.voice.read_speed = 125)
                    .unwrap();
                this.toggle_thread_grouping(cx);
                assert_eq!(this.settings.project_folders, !grouped);
                let saved = this.engine.settings().unwrap();
                assert_eq!(saved.project_folders, !grouped);
                assert_eq!(saved.voice.read_speed, 125);

                this.toggle_theme_editor(&ToggleThemeEditor, window, cx);
                assert!(this.panel == Panel::Settings);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                let view = this.settings_view.as_ref().unwrap().0.clone();
                assert!(view.read(cx).theme_editor_open());
                this.toggle_theme_editor(&ToggleThemeEditor, window, cx);
                assert!(this.panel != Panel::Settings);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_link_s_provider_and_model_are_taken_when_they_are_set_up(cx: &mut TestAppContext) {
        let (owner, _, _, _dirs) = window_with_chats(cx, &["One"]);
        cx.update(|app| {
            owner.update(app, |this, cx| {
                let offline = this.agents.iter().position(|a| a.offline).unwrap();
                let provider = this.agents[offline].provider.clone();
                let model = this.agents[offline].model.clone();
                let wants = LinkWants {
                    repo: None,
                    provider: Some(provider),
                    model: Some(model.to_uppercase()),
                };
                this.take_link_wants(&wants, cx);
                assert_eq!(this.agent_ix, offline);
                assert_eq!(this.selected_model.as_deref(), Some(model.as_str()));
                let unknown = LinkWants {
                    provider: Some("nobody".into()),
                    ..LinkWants::default()
                };
                this.take_link_wants(&unknown, cx);
                assert_eq!(this.agent_ix, offline);
            });
        });
    }
}
