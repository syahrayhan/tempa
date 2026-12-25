//! An agent's own command reaches it exactly as typed.

mod common;

use common::Fixture;
use perihelion_acp::AgentEvent;
use perihelion_engine::{Isolation, UserMessageContext};

#[test]
fn a_command_is_the_whole_prompt_and_the_preamble_follows_it() {
    let fx = Fixture::new();
    let thread = fx.thread("Commands", Isolation::ProjectRoot);
    let plan = fx
        .engine
        .begin_turn_with_context(
            &thread.id,
            &fx.a,
            "/compact",
            false,
            UserMessageContext::default().as_agent_command(),
        )
        .unwrap();
    assert_eq!(plan.prompt_text, "/compact");
    assert!(plan.needs_new_native_session);

    let mut recorder = fx.engine.recorder(&plan);
    recorder.apply(&AgentEvent::SessionStarted {
        session_id: "native".into(),
    });
    recorder.apply(&AgentEvent::PromptFinished {
        session_id: "native".into(),
        stop_reason: "end_turn".into(),
    });

    let next = fx
        .engine
        .begin_turn(&thread.id, &fx.a, "carry on", true)
        .unwrap();
    assert!(!next.needs_new_native_session);
    assert!(next.prompt_text.contains("### Repository map"));
    assert!(next.prompt_text.ends_with("carry on"));
}

#[test]
fn a_command_sent_as_an_ordinary_message_gets_the_prefix_it_would_have_had() {
    let fx = Fixture::new();
    let thread = fx.thread("Plan", Isolation::ProjectRoot);
    let context = || {
        UserMessageContext::default()
            .as_agent_command()
            .with_downgrade_prefix("[plan] ")
    };
    let mut plan = fx
        .engine
        .begin_turn_with_context(&thread.id, &fx.a, "/deploy", false, context())
        .unwrap();
    assert_eq!(plan.prompt_text, "/deploy");
    let mut recorder = fx.engine.recorder(&plan);
    recorder.apply(&AgentEvent::SessionStarted {
        session_id: "native".into(),
    });
    recorder.apply(&AgentEvent::PromptFinished {
        session_id: "native".into(),
        stop_reason: "end_turn".into(),
    });

    // Another agent has to be handed the history, so this is no command.
    plan = fx
        .engine
        .begin_turn_with_context(&thread.id, &fx.b, "/deploy", false, context())
        .unwrap();
    assert!(plan.handoff.is_some());
    assert!(
        plan.prompt_text.contains("[plan] /deploy"),
        "{}",
        plan.prompt_text
    );
    assert_eq!(plan.user_item.text, "/deploy");
}
