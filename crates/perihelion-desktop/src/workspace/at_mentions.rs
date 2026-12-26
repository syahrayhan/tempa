//! `@` beyond files: chats, models and projects, with T3 Code's groups and order. A chat
//! becomes a chip that the agent reads on demand; a project and a model become words.

use super::suggestions::{Pick, Suggestion};
use super::*;

impl Workspace {
    /// The chats, models and projects the `@` word names, in T3 Code's order.
    pub(super) fn named_rows(&self, query: &str) -> Vec<Suggestion> {
        let mut rows = self.chat_rows(query);
        rows.extend(self.model_mention_rows(query));
        rows.extend(self.project_rows(query));
        rows
    }

    fn chat_rows(&self, query: &str) -> Vec<Suggestion> {
        let Some(open) = &self.open else {
            return Vec::new();
        };
        // Without chat sharing the agent cannot read a chat, so its quotes are picked
        // by hand, which stays within one project.
        let chats: Vec<&Thread> = self
            .projects
            .iter()
            .filter(|entry| {
                self.settings.share_chats_with_agents || entry.project.id == open.project.id
            })
            .flat_map(|entry| &entry.threads)
            .filter(|thread| thread.id != open.thread.id)
            .collect();
        let titles: Vec<(&str, i64)> = chats
            .iter()
            .map(|thread| (thread.title.as_str(), thread.updated_at))
            .collect();
        perihelion_engine::rank_chats(query, &titles, now_ms())
            .into_iter()
            .map(|ix| Suggestion {
                label: chats[ix].title.clone(),
                description: "Thread".into(),
                pick: Pick::Chat(chats[ix].id.clone()),
            })
            .collect()
    }

    fn model_mention_rows(&self, query: &str) -> Vec<Suggestion> {
        if query.len() < 2 {
            return Vec::new();
        }
        let models: Vec<_> = self
            .pickable_agents()
            .into_iter()
            .flat_map(|ix| self.agent_models(ix))
            .collect();
        let names: Vec<(&str, &str, &str)> = models
            .iter()
            .map(|model| {
                let agent = self.agents[model.agent].label.as_str();
                (model.label.as_str(), model.id.as_str(), agent)
            })
            .collect();
        perihelion_engine::rank_models(query, &names)
            .into_iter()
            .map(|ix| {
                let model = &models[ix];
                let agent = &self.agents[model.agent];
                Suggestion {
                    label: model.label.clone(),
                    description: agent.label.clone(),
                    pick: Pick::Model(format!("model:{}/{}", agent.provider_scope(), model.id)),
                }
            })
            .collect()
    }

    fn project_rows(&self, query: &str) -> Vec<Suggestion> {
        let projects: Vec<&Project> = self
            .projects
            .iter()
            .filter(|entry| !entry.scratch && !entry.meta.archived)
            .map(|entry| &entry.project)
            .collect();
        let names: Vec<(&str, &str)> = projects
            .iter()
            .map(|project| (project.name.as_str(), project.root_path.as_str()))
            .collect();
        perihelion_engine::rank_projects(query, &names)
            .into_iter()
            .map(|ix| Suggestion {
                label: projects[ix].name.clone(),
                description: projects[ix].root_path.clone(),
                pick: Pick::Project(projects[ix].root_path.clone()),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    /// The window on the first chat, its composer focused and `typed` in it.
    fn typed(
        cx: &mut TestAppContext,
        sharing: bool,
        text: &str,
    ) -> (
        Entity<Workspace>,
        AnyWindowHandle,
        Vec<ThreadId>,
        [tempfile::TempDir; 2],
    ) {
        let (view, window, ids, dirs) =
            window_with_chats(cx, &["One", "Fix the login page", "Release notes"]);
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| {
                view.settings.share_chats_with_agents = sharing;
                view.open_thread(&ids[0], w, cx);
                view.composer.update(cx, |state, cx| state.focus(w, cx));
            });
            w.render_frame(app);
            w.input(text, app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| w.render_frame(app))
            .unwrap();
        (view, window, ids, dirs)
    }

    fn press(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
        cx.update_window(window, |_, w, app| {
            w.press(key, app);
            w.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn a_chat_picked_by_title_is_a_chip_the_agent_reads(cx: &mut TestAppContext) {
        let (view, window, ids, _dirs) = typed(cx, true, "compare with @login");
        press(cx, window, "enter");
        cx.update(|app| {
            let view = view.read(app);
            let draft = view.current_draft(app);
            assert_eq!(draft.text, "compare with ");
            let prompt = draft.prompt();
            assert!(prompt.contains(ids[1].as_str()), "{prompt}");
            assert!(prompt.contains("read_chat"), "{prompt}");
            assert!(view.engine.store().list_runs(&ids[0]).unwrap().is_empty());
        });
    }

    #[gpui_kit::test]
    fn without_sharing_a_chat_opens_the_excerpt_picker(cx: &mut TestAppContext) {
        let (view, window, _, _dirs) = typed(cx, false, "@release");
        press(cx, window, "enter");
        cx.update(|app| {
            let view = view.read(app);
            assert!(view.reference_picker.is_some());
            assert!(view.attached_references.is_empty());
        });
    }

    #[gpui_kit::test]
    fn a_project_is_written_as_its_full_folder(cx: &mut TestAppContext) {
        let (view, window, _, dirs) = typed(cx, true, "");
        let folder = tempfile::Builder::new().prefix("gadget").tempdir().unwrap();
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| {
                view.engine.add_project(folder.path()).unwrap();
                view.reload_projects();
                cx.notify();
            });
            w.input("@gadget", app);
        })
        .unwrap();
        cx.run_until_parked();
        press(cx, window, "enter");
        let root = folder.path().canonicalize().unwrap();
        cx.update(|app| {
            let text = view.read(app).composer.read(app).value().to_string();
            assert_eq!(text, format!("@{} ", root.display()));
        });
        drop(dirs);
    }

    #[gpui_kit::test]
    fn a_copied_link_pastes_as_the_chat_s_chip(cx: &mut TestAppContext) {
        let (view, window, ids, _dirs) = typed(cx, true, "");
        cx.update_window(window, |_, w, app| {
            w.right_click(SharedString::from(format!("thread-{}", ids[1])), app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            let mut menu = w.within("popup-menu");
            assert!(menu.find_by_label("Copy link").visible());
            menu.click(8usize, app);
            let copied = app.read_from_clipboard().and_then(|item| item.text());
            let link = format!("perihelion://thread/{}", ids[1]);
            assert_eq!(copied.as_deref(), Some(link.as_str()));
            view.update(app, |view, cx| {
                assert!(view.paste_chat_reference(&link, cx));
                assert_eq!(view.attached_references.len(), 1);
                // A link to this chat, or to none, pastes as the text it is.
                let own = format!("perihelion://thread/{}", ids[0]);
                assert!(!view.paste_chat_reference(&own, cx));
                let gone = format!("perihelion://thread/{}", ThreadId::generate());
                assert!(!view.paste_chat_reference(&gone, cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_chat_dragged_onto_the_composer_joins_it(cx: &mut TestAppContext) {
        let (view, window, ids, _dirs) = typed(cx, true, "");
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            view.update(app, |view, _| {
                view.settings.recover_composer_drafts = true;
                view.engine
                    .update_settings(|s| s.recover_composer_drafts = true)
                    .unwrap();
            });
            let row = SharedString::from(format!("thread-{}", ids[2]));
            w.drag_to(row, "composer", app);
            w.render_frame(app);
            assert_eq!(view.read(app).attached_references.len(), 1);
        })
        .unwrap();
        // The draft is saved as after a pick, once the typing delay has passed.
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|app| {
            let engine = &view.read(app).engine;
            let saved = engine.store().saved_composer_draft(&ids[0]).unwrap();
            assert_eq!(saved.unwrap().references.len(), 1);
        });
    }
}
