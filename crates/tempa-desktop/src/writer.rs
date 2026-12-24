//! What writes commit and pull request text for the diff and pull request views.

use std::path::Path;

use gpui_kit::{App, Window};
use tempa_core::ThreadId;
use tempa_engine::{Engine, TextModel};

/// The engine, and the chat whose agent writes when no model is chosen.
#[derive(Clone)]
pub(crate) struct Writer {
    engine: Engine,
    thread: ThreadId,
}

impl Writer {
    /// `None` while text generation for source control is off.
    pub(crate) fn new(engine: &Engine, thread: &ThreadId) -> Option<Self> {
        let settings = engine.settings().ok()?;
        (*settings.text_generation.source_control() != TextModel::Off).then(|| Self {
            engine: engine.clone(),
            thread: thread.clone(),
        })
    }

    /// Blocking: a subject and, after an empty line, a body for the changes in `dir`.
    pub(crate) fn commit_message(&self, dir: &Path, staged_only: bool) -> Result<String, String> {
        self.engine
            .write_commit_message(
                Some(&self.thread),
                dir,
                staged_only,
                tempa_engine::WRITE_TIMEOUT,
            )
            .map_err(|error| format!("Couldn't write a commit message: {error}"))?
            .ok_or_else(|| "Couldn't write a commit message. Write one yourself.".to_owned())
    }

    /// Blocking: a title and a body for the branch's pull request.
    pub(crate) fn pull_request(
        &self,
        dir: &Path,
        timeout: std::time::Duration,
    ) -> Result<(String, String), String> {
        self.engine
            .write_pull_request(Some(&self.thread), dir, timeout)
            .map_err(|error| format!("Couldn't write the pull request: {error}"))?
            .ok_or_else(|| "Couldn't write the pull request. Write it yourself.".to_owned())
    }
}

/// Asks before text the user typed is written over.
pub(crate) fn confirm_replace(
    title: &'static str,
    window: &mut Window,
    cx: &mut App,
    replace: impl Fn(&mut Window, &mut App) + 'static,
) {
    let replace = std::rc::Rc::new(replace);
    crate::motion::alert(window, cx, move |alert, _, _| {
        let replace = replace.clone();
        alert
            .title(title)
            .description("The generated text takes the place of what you typed.")
            .confirm()
            .ok_text("Replace")
            .on_ok(move |_, window, cx| {
                replace(window, cx);
                true
            })
    });
}
