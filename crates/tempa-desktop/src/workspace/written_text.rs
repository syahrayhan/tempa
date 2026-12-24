//! Text a model writes for a chat: its title and its new branch's name.

use super::*;

impl Workspace {
    /// After the first message: a written title in place of `placeholder`, and
    /// a name for the new worktree's branch. A failure leaves both as they are.
    pub(super) fn write_names(
        &mut self,
        thread_id: ThreadId,
        placeholder: String,
        message: String,
        cx: &mut Context<Self>,
    ) {
        let (engine, id, text) = (self.engine.clone(), thread_id.clone(), message.clone());
        let title = cx.background_spawn(async move {
            match engine.write_title(&id, &text)? {
                Some(title) => engine.replace_title(&id, &placeholder, &title),
                None => Ok(false),
            }
        });
        let (engine, id) = (self.engine.clone(), thread_id.clone());
        let branch =
            cx.background_spawn(async move { Ok(engine.write_branch(&id, &message)?.is_some()) });
        for (what, task) in [("title", title), ("branch name", branch)] {
            let id = thread_id.clone();
            cx.spawn(async move |this, cx| {
                let written: tempa_engine::Result<bool> = task.await;
                match written {
                    Ok(true) => drop(this.update(cx, |this, cx| this.names_written(&id, cx))),
                    Ok(false) => {}
                    Err(error) => log::warn!("couldn't write the chat's {what}: {error}"),
                }
            })
            .detach();
        }
    }

    /// Writes a new title from the whole chat. A rename made meanwhile wins.
    pub(super) fn regenerate_title(&mut self, thread_id: ThreadId, cx: &mut Context<Self>) {
        if !self.regenerating_titles.insert(thread_id.clone()) {
            return;
        }
        let (engine, id) = (self.engine.clone(), thread_id.clone());
        let task = cx.background_spawn(async move {
            match engine.regenerate_title(&id)? {
                Some((previous, title)) => engine.replace_title(&id, &previous, &title),
                None => Ok(false),
            }
        });
        cx.spawn(async move |this, cx| {
            let written: tempa_engine::Result<bool> = task.await;
            let _ = this.update(cx, |this, cx| {
                this.regenerating_titles.remove(&thread_id);
                match written {
                    Ok(_) => this.names_written(&thread_id, cx),
                    Err(error) => this.fail("Failed to regenerate thread title", error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Shows the title and branch the store now has.
    fn names_written(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        if let Ok(Some(thread)) = self.engine.store().get_thread(thread_id)
            && let Some(open) = &mut self.open
            && open.thread.id == *thread_id
        {
            open.thread.title = thread.title;
            open.thread.branch = thread.branch;
        }
        self.reload_projects();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::unsaved_tests::{open_workspace, two_chats};
    use gpui_kit::TestAppContext;
    use std::io::{Read, Write};
    use tempa_engine::{GeneratorKind, TextModel};

    /// A model server on this computer that answers every request with `title`.
    fn title_server(title: &'static str) -> String {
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
                    let whole = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                        head.split("content-length:")
                            .nth(1)
                            .and_then(|rest| rest.lines().next())
                            .and_then(|length| length.trim().parse::<usize>().ok())
                            .is_some_and(|length| body.len() >= length)
                    });
                    if read == 0 || whole {
                        break;
                    }
                }
                let content = format!("{{\\\"title\\\":\\\"{title}\\\"}}");
                let body = format!(
                    "{{\"choices\":[{{\"finish_reason\":\"stop\",\"message\":{{\"content\":\"{content}\"}}}}]}}"
                );
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    }

    #[gpui_kit::test]
    fn a_written_title_replaces_only_the_placeholder(cx: &mut TestAppContext) {
        let chats = two_chats();
        let id = chats
            .engine
            .add_text_generator(
                GeneratorKind::Custom,
                "Local",
                &title_server("Fix the login"),
                "",
            )
            .unwrap();
        let mut settings = chats.engine.settings().unwrap();
        settings.text_generation.model = TextModel::Generator {
            id,
            model: "mini".into(),
        };
        chats.engine.save_settings(&settings).unwrap();
        let (_, ws) = open_workspace(&chats, cx);

        ws.update(cx, |ws, cx| {
            ws.write_names(chats.a.clone(), "A".into(), "the login fails".into(), cx);
            // Renamed since: this one's placeholder is no longer its title.
            ws.write_names(chats.b.clone(), "first words".into(), "hello".into(), cx);
        });
        cx.run_until_parked();
        let title = |id| chats.engine.store().get_thread(id).unwrap().unwrap().title;
        assert_eq!(title(&chats.a), "Fix the login");
        assert_eq!(title(&chats.b), "B");
    }
}
