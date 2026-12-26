//! What writes commit and pull request text for the diff and pull request views.

use std::path::Path;

use gpui_kit::{App, Window};
use perihelion_core::ThreadId;
use perihelion_engine::{Engine, TextModel};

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
                perihelion_engine::WRITE_TIMEOUT,
            )
            .map_err(|error| format!("Couldn't write a commit message: {error}"))?
            .ok_or_else(|| "Couldn't write a commit message. Write one yourself.".to_owned())
    }

    /// Blocking: the message of a commit whose box is empty. The chat's title
    /// when none can be written, so the commit still goes on.
    pub(crate) fn commit_message_or_title(
        &self,
        dir: &Path,
        staged_only: bool,
    ) -> Result<String, String> {
        self.engine
            .commit_message_or_title(&self.thread, dir, staged_only)
            .map_err(|error| format!("Couldn't write a commit message: {error}"))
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
    crate::dialogs::alert(window, cx, move |alert, _, _| {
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

#[cfg(test)]
pub(crate) mod test_server {
    use std::io::{Read, Write};

    /// A model server on this computer that answers every request with `body`.
    pub(crate) fn model_server(body: String) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = Vec::new();
                let mut part = [0; 4096];
                // The whole request: its headers, then as much body as they announce.
                loop {
                    let read = stream.read(&mut part).unwrap_or(0);
                    request.extend_from_slice(&part[..read]);
                    let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
                    let whole = text.split_once("\r\n\r\n").is_some_and(|(head, sent)| {
                        let announced = head
                            .split("content-length:")
                            .nth(1)
                            .and_then(|rest| rest.lines().next())
                            .and_then(|length| length.trim().parse::<usize>().ok());
                        // A request without a body, such as a list of models.
                        announced.is_none_or(|length| sent.len() >= length)
                    });
                    if read == 0 || whole {
                        break;
                    }
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    }
}
