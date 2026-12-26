//! A recording of the browser pane goes into the draft of the chat it was started in, open
//! or not.

use std::path::PathBuf;

use gpui_kit::{App, Context, Global, SharedString};
use perihelion_core::ThreadId;

use super::Workspace;
use super::util::attachment_label;

/// Where a recording went whose window was gone when it was written, for the next one to say.
struct LeftNotice(SharedString);

impl Global for LeftNotice {}

/// What the last window left to say.
pub(super) fn left_notice(cx: &mut App) -> Option<SharedString> {
    cx.has_global::<LeftNotice>()
        .then(|| cx.remove_global::<LeftNotice>().0)
}

impl Workspace {
    pub(super) fn recording_started(
        &mut self,
        written: async_channel::Receiver<Result<PathBuf, String>>,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let Ok(written) = written.recv().await else {
                return;
            };
            let said = this.update(cx, |this, cx| this.recording_ended(&chat, &written, cx));
            if said.is_err() {
                let notice = match written {
                    Ok(path) => format!("Recording saved to {}", path.display()),
                    Err(reason) => reason,
                };
                cx.update(|cx| cx.set_global(LeftNotice(notice.into())));
            }
        })
        .detach();
    }

    fn recording_ended(
        &mut self,
        chat: &ThreadId,
        written: &Result<PathBuf, String>,
        cx: &mut Context<Self>,
    ) {
        let said = match written {
            Err(reason) => reason.clone(),
            Ok(path) => match self.draft_workdir(chat) {
                // The chat is gone, the file is not.
                None => format!("Recording saved to {}", path.display()),
                Some(workdir) => {
                    let shown = attachment_label(path, &workdir);
                    if self.open.as_ref().is_some_and(|o| &o.thread.id == chat) {
                        self.attached_files.push(shown);
                        self.schedule_composer_draft_save(cx);
                        format!("Recording added to this draft: {}", path.display())
                    } else {
                        let draft = self.parked_draft(chat);
                        draft.files.push(shown);
                        let draft = draft.clone();
                        self.persist_composer_draft(chat, &draft);
                        format!(
                            "Recording added to the draft of \u{201c}{}\u{201d}: {}",
                            self.thread_title(chat),
                            path.display()
                        )
                    }
                }
            },
        };
        self.notice = Some(said.into());
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Panel, Surface};
    use super::*;
    use crate::browser_view::BrowserEvent;
    use gpui_kit::{AppContext as _, TestAppContext, base::Root, px, size};
    use perihelion_engine::{Engine, Isolation};

    #[gpui_kit::test]
    fn a_recording_is_attached_to_the_draft_of_the_thread_it_started_in(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let [first, second] = ["First", "Second"].map(|name| {
            engine
                .create_thread(&project.id, name, Isolation::ProjectRoot)
                .unwrap()
                .id
        });
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, cx| {
            let view = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let workspace = owner.unwrap();
        let file = data.path().join("screenshots/browser-recording-1.mp4");
        let [(here, to_here), (there, to_there)] = [(); 2].map(|_| async_channel::bounded(1));
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.open_thread(&first, window, cx);
                workspace.show_browser(window, cx);
                let (browser, _) = workspace.browser.as_ref().unwrap();
                browser.update(cx, |_, cx| {
                    cx.emit(BrowserEvent::RecordingStarted(to_here));
                    cx.emit(BrowserEvent::RecordingStarted(to_there));
                });
            });
        })
        .unwrap();
        cx.run_until_parked();
        here.try_send(Ok(file.clone())).unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                assert_eq!(workspace.attached_files, [file.to_string_lossy()]);
                workspace.attached_files.clear();
                // Another chat is opened before the second is written.
                workspace.open_thread(&second, window, cx);
            });
        })
        .unwrap();
        there.try_send(Ok(file.clone())).unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, cx| {
            workspace.update(cx, |workspace, _| {
                assert!(workspace.attached_files.is_empty());
                assert_eq!(
                    workspace.parked_draft(&first).files,
                    [file.to_string_lossy()]
                );
                let notice = workspace.notice.as_ref().unwrap();
                assert!(
                    notice.contains("draft of \u{201c}First\u{201d}"),
                    "{notice}"
                );
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn only_the_full_pane_of_the_open_chat_keeps_recording(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let [first, second] = ["First", "Second"].map(|name| {
            engine
                .create_thread(&project.id, name, Isolation::ProjectRoot)
                .unwrap()
                .id
        });
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, cx| {
            let view = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let workspace = owner.unwrap();
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let full = |w: &Workspace| w.full_pane_for(Surface::Browser, &first, false);
                workspace.open_thread(&first, window, cx);
                workspace.show_browser(window, cx);
                assert_eq!(full(workspace), Some(first.clone()));
                assert_eq!(
                    workspace.full_pane_for(Surface::Browser, &first, true),
                    None
                );
                workspace.panel = Panel::Settings;
                assert_eq!(full(workspace), None);
                workspace.panel = Panel::Chat;
                workspace.close_right_panel(window, cx);
                assert_eq!(full(workspace), None);
                workspace.show_browser(window, cx);
                workspace.open_thread(&second, window, cx);
                workspace.show_browser(window, cx);
                assert_eq!(full(workspace), None);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_recording_written_after_its_window_closed_is_said_by_the_next(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        engine
            .create_thread(&project.id, "First", Isolation::ProjectRoot)
            .unwrap();
        cx.update(gpui_kit::init);
        let (done, written) = async_channel::bounded(1);
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, cx| {
            let view = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let workspace = owner.take().unwrap();
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.recording_started(written, cx);
            });
            window.remove_window();
        })
        .unwrap();
        drop(workspace);
        cx.run_until_parked();
        done.try_send(Ok(data.path().join("kept.mp4"))).unwrap();
        cx.run_until_parked();
        let said = cx.update(left_notice);
        assert!(said.unwrap().starts_with("Recording saved to "));
    }
}
