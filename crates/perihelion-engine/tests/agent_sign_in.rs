//! Signing in to an agent through the methods it advertises over ACP, as the
//! Settings sign-in of ACP Registry agents does.

mod common;

use std::time::Duration;

use common::Fixture;
use perihelion_engine::AgentChoice;

/// The mock agent, requiring a sign-in before any session.
fn needs_sign_in(fx: &Fixture, terminal: bool) -> AgentChoice {
    let mut choice = fx.a.clone();
    choice
        .launch
        .env
        .push(("PERIHELION_MOCK_REQUIRE_AUTH".to_owned(), "1".to_owned()));
    if terminal {
        choice
            .launch
            .env
            .push(("PERIHELION_MOCK_TERMINAL_AUTH".to_owned(), "1".to_owned()));
    }
    choice
}

#[test]
fn lists_the_advertised_methods_and_signs_in_with_an_agent_method() {
    let fx = Fixture::new();
    let choice = needs_sign_in(&fx, true);
    let methods = fx.engine.agent_sign_in_methods(&choice).unwrap();
    let ids: Vec<_> = methods.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["mock-login", "mock-terminal"]);
    assert!(methods[1].terminal.is_some());

    fx.engine
        .sign_in_agent(&choice, "mock-login", Duration::from_secs(20))
        .unwrap();
    let err = fx
        .engine
        .sign_in_agent(&choice, "nope", Duration::from_secs(20))
        .unwrap_err();
    assert!(err.to_string().contains("sign-in failed"), "{err}");
    let err = fx
        .engine
        .sign_in_agent(&choice, "mock-terminal", Duration::from_secs(20))
        .unwrap_err();
    assert!(err.to_string().contains("terminal"), "{err}");
}

#[test]
fn an_agent_without_sign_in_lists_no_methods() {
    let fx = Fixture::new();
    assert!(fx.engine.agent_sign_in_methods(&fx.a).unwrap().is_empty());
}
