//! A recording of the browser pane goes into the draft of the thread it was started in.

use std::path::PathBuf;

use gpui_kit::{Context, EntityId};

use super::Workspace;
use super::util::attachment_label;

impl Workspace {
    pub(super) fn recording_started(&mut self, view: EntityId) {
        if let Some(open) = &self.open {
            self.recording_threads.insert(view, open.thread.id.clone());
        }
    }

    pub(super) fn recording_ended(
        &mut self,
        view: EntityId,
        written: &Result<PathBuf, String>,
        cx: &mut Context<Self>,
    ) {
        let thread = self.recording_threads.remove(&view);
        let open = self.open.as_ref().map(|open| &open.thread.id);
        match written {
            Err(reason) => self.notice = Some(reason.clone().into()),
            Ok(path) if thread.is_some() && thread.as_ref() == open => {
                let shown = attachment_label(path, &self.terminal_dir());
                self.attached_files.push(shown);
                self.schedule_composer_draft_save(cx);
            }
            // Another thread is on show: its draft is not the place.
            Ok(path) => {
                self.notice = Some(format!("Recording saved to {}", path.display()).into());
            }
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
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
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.open_thread(&first, window, cx);
                workspace.show_browser(window, cx);
                let (browser, _) = workspace.browser.as_ref().unwrap();
                browser.update(cx, |_, cx| {
                    cx.emit(BrowserEvent::RecordingStarted);
                    cx.emit(BrowserEvent::Recorded(Ok(file.clone())));
                });
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                assert_eq!(workspace.attached_files, [file.to_string_lossy()]);
                workspace.attached_files.clear();
                // The thread changed while recording: nothing is added to its draft.
                let (browser, _) = workspace.browser.as_ref().unwrap();
                browser.update(cx, |_, cx| cx.emit(BrowserEvent::RecordingStarted));
                cx.defer_in(window, move |workspace, window, cx| {
                    workspace.open_thread(&second, window, cx);
                    workspace.show_browser(window, cx);
                    let (browser, _) = workspace.browser.as_ref().unwrap();
                    let file = file.clone();
                    browser.update(cx, |_, cx| cx.emit(BrowserEvent::Recorded(Ok(file))));
                });
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, cx| {
            let view = workspace.read(cx);
            assert!(view.attached_files.is_empty());
            let notice = view.notice.as_ref().unwrap();
            assert!(notice.starts_with("Recording saved to "), "{notice}");
        })
        .unwrap();
    }
}
