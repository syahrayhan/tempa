//! The private card of an agent's `request_secret`. What is typed stays in the
//! card's fields until it is written to a private file (see the engine's
//! `secret_requests`), and only the file's path goes back to the agent.

use std::time::{Duration, Instant};

use super::*;
use gpui_kit::base::TestSupportExt as _;
use perihelion_engine::{BridgeCall, SecretAsk, SecretUnsaved};
use serde_json::{Value, json};

/// How often a waiting card checks that someone still waits for it.
const WATCH: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct SecretCards {
    cards: Vec<Card>,
    next: u64,
}

struct Card {
    id: u64,
    chat: ThreadId,
    /// The agent that asks, as the app names it.
    agent: SharedString,
    ask: SecretAsk,
    inputs: Vec<Entity<InputState>>,
    /// Who waits; taken when the card is answered.
    call: Option<BridgeCall>,
    saving: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

fn reply(call: BridgeCall, answer: Value) {
    call.answer(Ok(vec![
        json!({"type": "text", "text": answer.to_string()}),
    ]));
}

impl Workspace {
    pub(super) fn on_secret_request(
        &mut self,
        call: BridgeCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ask = match SecretAsk::parse(&call.args) {
            Ok(ask) => ask,
            Err(error) => return call.answer(Err(error)),
        };
        self.secret_cards.next += 1;
        let id = self.secret_cards.next;
        let mut subscriptions = Vec::new();
        let inputs = ask
            .fields
            .iter()
            .map(|field| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(field.placeholder.clone())
                        .masked(field.secret)
                });
                subscriptions.push(cx.subscribe_in(
                    &input,
                    window,
                    move |this, _, event: &InputEvent, window, cx| {
                        if let InputEvent::PressEnter { .. } = event {
                            this.save_secret(id, window, cx);
                        }
                    },
                ));
                input
            })
            .collect();
        let chat = call.chat.clone();
        let (deadline, stopped) = (
            call.deadline.min(Instant::now() + ask.wait),
            call.stop_flag(),
        );
        let agent = self.asking_agent(&chat);
        self.secret_cards.cards.push(Card {
            id,
            agent,
            chat: chat.clone(),
            ask,
            inputs,
            call: Some(call),
            saving: false,
            error: None,
            _subscriptions: subscriptions,
        });
        // Ends the card when the agent's turn is stopped or nobody answers.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH).await;
                let gone = this.update(cx, |this, cx| {
                    let Some(card) = this.secret_card(id) else {
                        return true;
                    };
                    let why = if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                        SecretUnsaved::Cancelled
                    } else if Instant::now() >= deadline {
                        SecretUnsaved::TimedOut
                    } else {
                        return false;
                    };
                    // A value being written still reaches the agent.
                    if card.saving {
                        return false;
                    }
                    this.close_secret_card(id, why, cx);
                    true
                });
                if gone.unwrap_or(true) {
                    break;
                }
            }
        })
        .detach();
        self.notify_thread(&chat, NoticeKind::Approval, "asks for a secret", cx);
        cx.notify();
    }

    fn secret_card(&mut self, id: u64) -> Option<&mut Card> {
        self.secret_cards
            .cards
            .iter_mut()
            .find(|card| card.id == id)
    }

    fn close_secret_card(&mut self, id: u64, why: SecretUnsaved, cx: &mut Context<Self>) {
        let Some(ix) = self.secret_cards.cards.iter().position(|c| c.id == id) else {
            return;
        };
        if let Some(call) = self.secret_cards.cards.remove(ix).call {
            reply(call, why.answer());
        }
        cx.notify();
    }

    fn save_secret(&mut self, id: u64, _: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let Some(card) = self.secret_card(id).filter(|card| !card.saving) else {
            return;
        };
        let values: Vec<String> = card
            .inputs
            .iter()
            .map(|input| input.read(cx).value().trim().to_owned())
            .collect();
        let missing = card
            .ask
            .fields
            .iter()
            .zip(&values)
            .find(|(field, value)| !field.optional && value.is_empty());
        let error = match missing {
            Some((field, _)) => Some(format!("Enter a value for {}.", field.label)),
            None if values.iter().all(String::is_empty) => Some("Enter a value.".to_owned()),
            None => None,
        };
        card.error = error.map(SharedString::from);
        if card.error.is_some() {
            return cx.notify();
        }
        card.saving = true;
        let ask = card.ask.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move { engine.save_secret_answer(&ask, &values) })
                .await;
            let _ = this.update(cx, |this, cx| match saved {
                Ok(answer) => {
                    let cards = &mut this.secret_cards.cards;
                    if let Some(ix) = cards.iter().position(|card| card.id == id)
                        && let Some(call) = cards.remove(ix).call
                    {
                        reply(call, answer);
                    }
                    cx.notify();
                }
                Err(error) => {
                    if let Some(card) = this.secret_card(id) {
                        card.saving = false;
                        card.error = Some(error.to_string().into());
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Puts a pasted key into the newest empty hidden field of `chat`'s cards.
    pub(super) fn fill_secret_card(
        &mut self,
        chat: &ThreadId,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let empty = self
            .secret_cards
            .cards
            .iter()
            .rev()
            .filter(|card| card.chat == *chat && !card.saving)
            .find_map(|card| {
                let fields = card.ask.fields.iter().zip(&card.inputs);
                fields
                    .filter(|(field, input)| field.secret && input.read(cx).value().is_empty())
                    .map(|(_, input)| input.clone())
                    .next()
            });
        let Some(input) = empty else {
            return false;
        };
        let value = value.to_owned();
        // The composer is still handling the paste.
        window.defer(cx, move |window, cx| {
            input.update(cx, |input, cx| {
                input.set_value(value, window, cx);
                input.focus(window, cx);
            });
        });
        true
    }

    /// Who works in `chat`, by the app's records and not by what it sends.
    fn asking_agent(&self, chat: &ThreadId) -> SharedString {
        let store = self.engine.store();
        let active = store
            .get_thread(chat)
            .ok()
            .flatten()
            .and_then(|thread| thread.active_session_id);
        store
            .list_sessions(chat)
            .unwrap_or_default()
            .into_iter()
            .find(|session| Some(&session.id) == active.as_ref())
            .map_or_else(
                || "The agent".into(),
                |session| self.agent_label(&session.provider, &session.model),
            )
    }

    /// The cards of the open chat.
    pub(super) fn render_secret_cards(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.secret_cards
            .cards
            .iter()
            .filter(|card| card.chat == open.thread.id)
            .map(|card| self.render_secret_card(card, cx))
            .collect()
    }

    fn render_secret_card(&self, card: &Card, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let id = card.id;
        let several = card.ask.fields.len() > 1 || card.ask.fields[0].name.is_some();
        let note = if several {
            "Kept out of chat, in private files this agent's commands can read for 24 hours"
        } else {
            "Kept out of chat, in a private file this agent's commands can read for 24 hours"
        };
        let title = format!("{} asks for a secret", card.agent);
        let fields = card
            .ask
            .fields
            .iter()
            .zip(&card.inputs)
            .map(|(field, input)| {
                let label = if field.optional {
                    format!("{} (optional)", field.label)
                } else {
                    field.label.clone()
                };
                let mut control = Input::new(input)
                    .small()
                    .disabled(card.saving)
                    .aria_label(label.clone());
                if field.secret {
                    control = control.mask_toggle();
                }
                v_flex()
                    .gap_1()
                    .when(several, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(palette.text_secondary)
                                .child(label),
                        )
                    })
                    .child(control)
            });
        v_flex()
            .id(("secret-card", id))
            .test_support()
            .role(gpui_kit::Role::Group)
            .aria_label(format!("{title}. {}. {note}", card.ask.label))
            .px_3()
            .py_2()
            .gap_2()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(palette.warning.opacity(0.35))
            .bg(palette.warning_surface)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Icon::new(IconName::KeyRound)
                            .small()
                            .text_color(palette.warning),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(title)),
            )
            // The agent's own words, set apart from the app's.
            .child(
                v_flex()
                    .pl_2()
                    .gap_1()
                    .border_l_2()
                    .border_color(palette.warning.opacity(0.35))
                    .child(div().text_sm().child(card.ask.label.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(card.ask.reason.clone()),
                    ),
            )
            .children(
                card.ask
                    .url
                    .clone()
                    .zip(card.ask.url_host())
                    .map(|(url, host)| {
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().flex_none().text_xs().font_medium().child(host))
                            .child(
                                div().min_w_0().child(
                                    Button::new(("secret-link", id))
                                        .link()
                                        .xsmall()
                                        .label(url.clone())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Err(why) = crate::links::open_url(&url, cx) {
                                                this.notice = Some(why.into());
                                                cx.notify();
                                            }
                                        })),
                                ),
                            )
                    }),
            )
            .children(fields)
            .children(
                card.error
                    .clone()
                    .map(|error| div().text_xs().text_color(cx.theme().danger).child(error)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(note),
                    )
                    .child(
                        Button::new(("secret-save", id))
                            .primary()
                            .small()
                            .label("Save securely")
                            .disabled(card.saving)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.save_secret(id, window, cx)
                            })),
                    )
                    .child(
                        Button::new(("secret-decline", id))
                            .ghost()
                            .small()
                            .label("Decline")
                            .disabled(card.saving)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_secret_card(id, SecretUnsaved::Declined, cx)
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use gpui_kit::component::Root;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, TestAppContext};
    use std::collections::HashMap;
    use std::io::{BufRead as _, BufReader, Write as _};

    const SECRET: &str = "sk-test-0123456789";

    /// Sends what the MCP server would, and waits for the app's one line.
    fn over_the_bridge(
        env: &HashMap<String, String>,
        chat: &ThreadId,
    ) -> std::thread::JoinHandle<String> {
        let socket = env["PERIHELION_BRIDGE_SOCKET"].clone();
        let line = json!({
            "token": env["PERIHELION_BRIDGE_TOKEN"],
            "chat": chat.to_string(),
            "tool": "request_secret",
            "args": {"label": "Deploy key", "reason": "For the deploy"},
            "timeout_ms": 30_000,
        });
        std::thread::spawn(move || {
            let mut stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
            writeln!(stream, "{line}").unwrap();
            let mut answer = String::new();
            BufReader::new(stream).read_line(&mut answer).unwrap();
            answer
        })
    }

    #[gpui_kit::test]
    fn a_secret_card_answers_with_a_file_and_never_with_the_value(cx: &mut TestAppContext) {
        // Socket paths are short.
        let data = tempfile::Builder::new()
            .prefix("ts")
            .tempdir_in("/tmp")
            .unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine.set_builtin_mcp(Some(perihelion_acp::McpServerSpec {
            name: perihelion_engine::MCP_SERVER_NAME.to_owned(),
            command: "perihelion".to_owned(),
            ..Default::default()
        }));
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "One", Isolation::ProjectRoot)
            .unwrap()
            .id;
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        cx.executor().allow_parking();
        let (engine2, path) = (engine.clone(), data.path().to_path_buf());
        let mut owner = None;
        let window = cx.open_window(
            gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(780.)),
            |window, app| {
                let entity = app.new(|cx| Workspace::new(engine2, path, window, cx));
                owner = Some(entity.clone());
                Root::new(entity, window, app)
            },
        );
        let (owner, window) = (owner.unwrap(), AnyWindowHandle::from(window));
        cx.run_until_parked();

        let mut launch = perihelion_engine::McpLaunch::default();
        engine.offer_html_render(&mut launch.servers);
        engine.offer_secret_requests(&mut launch, &chat);
        let env: HashMap<_, _> = launch.servers[0].env.iter().cloned().collect();
        assert!(env.contains_key("PERIHELION_BRIDGE_NO_BROWSER"));

        let wait_for_card = |cx: &mut TestAppContext| {
            for _ in 0..600 {
                cx.run_until_parked();
                if cx.update(|cx| !owner.read(cx).secret_cards.cards.is_empty()) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("no card");
        };
        let finish = |cx: &mut TestAppContext, asked: std::thread::JoinHandle<String>| {
            for _ in 0..600 {
                cx.run_until_parked();
                if asked.is_finished() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(asked.is_finished(), "no answer");
            let answer: Value = serde_json::from_str(&asked.join().unwrap()).unwrap();
            let text = answer["content"][0]["text"].as_str().unwrap().to_owned();
            serde_json::from_str::<Value>(&text).unwrap()
        };

        let asked = over_the_bridge(&env, &chat);
        wait_for_card(cx);
        cx.update_window(window, |_, window, cx| {
            owner.update(cx, |this, cx| this.open_thread(&chat, window, cx));
            window.render_frame(cx);
            let id = owner.read(cx).secret_cards.cards[0].id;
            let card = window.find(("secret-card", id));
            let said = card.label().unwrap();
            assert!(
                said.starts_with("The agent asks for a secret. Deploy key."),
                "{said}"
            );
            owner.update(cx, |this, cx| {
                let id = this.secret_cards.cards[0].id;
                this.save_secret(id, window, cx);
                assert!(this.secret_cards.cards[0].error.is_some(), "empty");
                let input = this.secret_cards.cards[0].inputs[0].clone();
                input.update(cx, |input, cx| input.set_value(SECRET, window, cx));
                this.save_secret(id, window, cx);
            });
        })
        .unwrap();
        let answer = finish(cx, asked);
        assert_eq!(answer["status"], "saved");
        assert!(!answer.to_string().contains(SECRET));
        let file = answer["file"].as_str().unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), SECRET);
        cx.update(|cx| assert!(owner.read(cx).secret_cards.cards.is_empty()));

        let asked = over_the_bridge(&env, &chat);
        wait_for_card(cx);
        cx.update(|cx| {
            owner.update(cx, |this, cx| {
                let id = this.secret_cards.cards[0].id;
                this.close_secret_card(id, SecretUnsaved::Declined, cx);
            });
        });
        assert_eq!(finish(cx, asked)["status"], "declined");

        // Stopping the turn closes the card.
        let asked = over_the_bridge(&env, &chat);
        wait_for_card(cx);
        engine.stop_browser_requests(&chat);
        cx.executor().advance_clock(WATCH);
        assert_eq!(finish(cx, asked)["status"], "cancelled");
    }
}
