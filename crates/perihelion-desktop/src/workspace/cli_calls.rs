//! What `perihelion thread` asks that only the window can do: answer a waiting
//! question, change a chat's agent, and settle it.

use perihelion_acp::Elicitation;
use perihelion_engine::{AgentEffect, message_answer};
use serde_json::{Value, json};

use super::*;

impl Workspace {
    /// The listed chat `id`; one made by another process since the last look is
    /// found too.
    fn cli_chat(&mut self, id: String) -> Result<ThreadId, String> {
        self.reload_projects();
        let id = ThreadId::from(id);
        if self.listed(&id).is_none() {
            return Err(format!("No chat has the id {id}."));
        }
        Ok(id)
    }

    pub(super) fn cli_settle(
        &mut self,
        id: String,
        settled: bool,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let id = self.cli_chat(id)?;
        let working = self.listed(&id).is_some_and(|thread| {
            matches!(
                thread.status,
                ThreadStatus::Running | ThreadStatus::NeedsApproval
            )
        });
        if settled && (working || self.thread_busy(&id)) {
            return Err("That chat is still working.".into());
        }
        self.settle_thread(&id, settled, cx);
        Ok(json!({"id": id.to_string(), "settled": settled}))
    }

    /// The message answers the question the chat waits on, as the composer
    /// does; with none on screen it is queued.
    pub(super) fn cli_send(
        &mut self,
        id: String,
        prompt: &str,
        fresh: bool,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let id = self.cli_chat(id)?;
        let mut open = self.questions_of(&id);
        let Some((asker, request)) = open.pop() else {
            let sent = self.engine.send_named_thread(id.as_str(), prompt, fresh);
            self.reload_projects();
            return sent;
        };
        if fresh {
            return Err(
                "That chat waits on a question, so --fresh can't start a new session. Answer it \
                 first: send without --fresh, or answer in Perihelion."
                    .into(),
            );
        }
        let elsewhere = "Answer it in Perihelion.";
        if !open.is_empty() {
            return Err(format!(
                "That chat waits on {} questions. Answer them in Perihelion.",
                open.len() + 1
            ));
        }
        let elicitation = self
            .cards
            .iter()
            .find(|card| card.asker == asker && card.request == request)
            .map(|card| card.view.read(cx).elicitation().clone());
        let Some(Elicitation::Form(form)) = elicitation else {
            return Err(format!("That question asks to open a link. {elsewhere}"));
        };
        let [question] = &form.questions[..] else {
            return Err(format!(
                "That chat waits on {} questions. Answer them in Perihelion.",
                form.questions.len()
            ));
        };
        if question.secret {
            return Err(format!("That question asks for a secret. {elsewhere}"));
        }
        let answer = message_answer(question, prompt).ok_or_else(|| {
            format!("That chat waits on a question this message does not answer. {elsewhere}")
        })?;
        let answers = [(question.id.clone(), answer)].into_iter().collect();
        self.answer_question(&asker, &request, Some((answers, Default::default())), cx);
        if self
            .questions_of(&id)
            .iter()
            .any(|(_, other)| *other == request)
        {
            return Err(format!("The answer couldn't be sent. {elsewhere}"));
        }
        Ok(json!({"id": id.to_string(), "delivery": "answered"}))
    }

    pub(super) fn cli_configure(
        &mut self,
        id: String,
        provider: Option<String>,
        model: Option<String>,
        options: &[(String, String)],
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let id = self.cli_chat(id)?;
        if let Some(provider) = provider {
            let mut selection = json!({"instanceId": provider, "model": model});
            if !options.is_empty() {
                selection["options"] = options
                    .iter()
                    .map(|(id, value)| json!({"id": id, "value": value}))
                    .collect();
            }
            let catalog = self.agent_catalog(&id, &id);
            let changed = self.engine.configure_named_chat(&id, selection, &catalog)?;
            for effect in changed.effects {
                if let AgentEffect::Configure {
                    chat,
                    agent,
                    model,
                    options,
                } = effect
                {
                    self.configure_chat_pick(chat, agent, model, options, cx);
                }
            }
        }
        let catalog = self.agent_catalog(&id, &id);
        let read = self
            .engine
            .configure_named_chat(&id, Value::Null, &catalog)?;
        let mut shown = read.reply["modelSelection"].clone();
        // A chat never set runs with what its last turn used.
        if shown["instanceId"].is_null()
            && let Ok(Some(run)) = self.engine.store().latest_run(&id)
            && let Ok(Some(session)) = self.engine.store().get_session(&run.session_id)
        {
            shown["instanceId"] = json!(session.provider);
            shown["model"] = json!(session.model);
        }
        Ok(shown)
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext, TestAppContext};

    #[gpui_kit::test]
    fn a_terminal_reads_a_chats_agent_and_settles_it_both_ways(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| {
                let id = ids[0].to_string();
                let shown = this.cli_configure(id.clone(), None, None, &[], cx).unwrap();
                assert!(shown["instanceId"].is_null(), "{shown}");
                let missing = this.cli_configure(id.clone(), Some("nobody".into()), None, &[], cx);
                assert!(missing.unwrap_err().contains("nobody"));
                for settled in [true, false] {
                    let done = this.cli_settle(id.clone(), settled, cx).unwrap();
                    assert_eq!(done["settled"], settled);
                }
                assert!(this.cli_settle("nope".into(), false, cx).is_err());
                let sent = this.cli_send(id.clone(), "hi", true, cx).unwrap();
                assert_eq!(sent["id"], id);
                let queued = this.engine.pending_agent_requests().unwrap();
                assert!(queued[0].fresh && queued[0].user);
            });
        })
        .unwrap();
    }
}
