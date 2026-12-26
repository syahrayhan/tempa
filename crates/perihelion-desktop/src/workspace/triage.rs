//! "Triage an issue": a chat without a project with the playbook attached and
//! the message ready for the user to finish. Nothing is sent for them.

use super::drafts::ComposerDraft;
use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use perihelion_engine::TRIAGE_PLAYBOOK_NAME;

/// The user writes what went wrong after it, so the first turn has both.
const PROMPT: &str = "Read the attached triage playbook and follow it. ";

impl Workspace {
    /// Whether the message being written is one to triage with.
    pub(super) fn is_triage_draft(&self) -> bool {
        self.attached_files.iter().any(|file| {
            std::path::Path::new(file)
                .file_name()
                .is_some_and(|name| name == TRIAGE_PLAYBOOK_NAME)
        })
    }

    pub(super) fn triage_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let written = cx
                .background_spawn(async move {
                    engine.write_triage_playbook(
                        env!("CARGO_PKG_VERSION"),
                        env!("PERIHELION_SOURCE_REV"),
                        env!("CARGO_PKG_REPOSITORY"),
                    )
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match written {
                    Ok(playbook) => this.open_triage_chat(playbook, window, cx),
                    Err(error) => this.fail("Couldn't start triage", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_triage_chat(&mut self, playbook: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.scratch_project() else {
            return;
        };
        // The empty chat on screen serves, and one already set up stays as it is.
        let here = self
            .open
            .as_ref()
            .filter(|open| open.project.id == project && self.open_is_new(open))
            .map(|open| open.thread.id.clone());
        if let Some(thread) = here {
            if self.is_triage_draft() {
                return self.show_triage_chat(window, cx);
            }
            if self.current_draft(cx).is_empty() {
                return self.fill_triage_draft(&thread, &playbook, window, cx);
            }
        }
        self.in_scratch_chat(window, cx, move |this, window, cx| {
            let Some(thread) = this.open.as_ref().map(|open| open.thread.id.clone()) else {
                return;
            };
            this.fill_triage_draft(&thread, &playbook, window, cx);
        });
    }

    fn fill_triage_draft(
        &mut self,
        thread: &ThreadId,
        playbook: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workdir = match self.engine.workdir_of(thread) {
            Ok(workdir) => workdir,
            Err(error) => return self.fail("Couldn't start triage", error),
        };
        let mut draft = ComposerDraft {
            text: PROMPT.into(),
            ..ComposerDraft::default()
        };
        composer_attachments::add_attachment(
            &mut draft.files,
            &mut draft.attachment_origins,
            playbook,
            &workdir,
            false,
        );
        self.recover_draft(thread, draft, window, cx);
        self.show_triage_chat(window, cx);
    }

    fn show_triage_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel = Panel::Chat;
        // At the end, where the user says what went wrong.
        self.composer.update(cx, |state, cx| {
            let end = state.value().len();
            state.set_selected_range(end..end, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }

    /// The line under "What went wrong?".
    pub(super) fn render_triage_line(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("triage-line")
            .test_support()
            .truncate()
            .font_medium()
            .text_color(cx.theme().muted_foreground)
            .tooltip(|window, cx| {
                Tooltip::new(
                    "The agent reads Perihelion's logs and source here, and asks before it \
                     applies a fix or posts anything.",
                )
                .build(window, cx)
            })
            .child(concat!("This machine · v", env!("CARGO_PKG_VERSION")))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, size, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn triage_opens_a_chat_without_project_with_the_playbook_and_sends_nothing(
        cx: &mut TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "First", Isolation::ProjectRoot)
            .unwrap()
            .id;
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        let triage = |cx: &mut TestAppContext| {
            cx.update_window(frame.into(), |_, window, app| {
                owner.update(app, |ws, cx| ws.triage_issue(window, cx));
            })
            .unwrap();
            cx.run_until_parked();
        };
        cx.update_window(frame.into(), |_, window, app| {
            owner.update(app, |ws, cx| {
                ws.open_thread(&chat, window, cx);
                ws.composer
                    .update(cx, |state, cx| state.set_value("Keep this", window, cx));
            });
        })
        .unwrap();

        triage(cx);
        let opened = cx
            .update_window(frame.into(), |_, window, app| {
                window.render_frame(app);
                assert!(window.try_find("triage-line").is_some());
                owner.update(app, |ws, cx| {
                    let open = ws.open.as_ref().unwrap();
                    assert!(engine.is_scratch_project(&open.project));
                    assert!(open.items.is_empty() && open.running.is_none());
                    assert_eq!(ws.composer.read(cx).value(), PROMPT);
                    assert_eq!(ws.composer.read(cx).cursor(), PROMPT.len());
                    assert_eq!(ws.attached_files.len(), 1);
                    let playbook = std::path::Path::new(&ws.attached_files[0]);
                    assert!(playbook.ends_with("triage/triage-playbook.md"));
                    assert!(playbook.is_file());
                    open.thread.id.clone()
                })
            })
            .unwrap();

        // Asked again, the chat that is ready is the one.
        triage(cx);
        cx.update_window(frame.into(), |_, window, app| {
            owner.update(app, |ws, cx| {
                assert_eq!(ws.open.as_ref().unwrap().thread.id, opened);
                assert_eq!(ws.attached_files.len(), 1);
                // The other chat kept what was written in it.
                ws.open_thread(&chat, window, cx);
                assert_eq!(ws.composer.read(cx).value(), "Keep this");
            });
        })
        .unwrap();
        assert!(engine.store().list_items(&opened).unwrap().is_empty());
    }
}
