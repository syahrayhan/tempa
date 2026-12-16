//! The project's check script after a turn.

mod common;

use common::Fixture;
use tempa_engine::Isolation;

#[test]
fn the_check_runs_after_a_turn_that_changed_files() {
    let fx = Fixture::new();
    let thread = fx.thread("Check", Isolation::Worktree);
    let mut driver = fx.driver();

    // Without a check script nothing runs, even in goal mode.
    driver.turn(&thread, &fx.a, "please edit the readme");
    assert_eq!(fx.engine.check_after_turn(&thread.id, true).unwrap(), None);

    std::fs::write(
        fx.project_dir.join("tempa.json"),
        r#"{"scripts":{"check":"test -f TEMPA_MOCK.md && echo checked"}}"#,
    )
    .unwrap();
    let outcome = fx
        .engine
        .check_after_turn(&thread.id, false)
        .unwrap()
        .expect("the edit turn runs the check");
    assert!(outcome.passed, "{outcome:?}");
    assert!(outcome.output.contains("checked"));

    // A turn that only talked doesn't, unless goal mode asks.
    driver.turn(&thread, &fx.a, "just say hi");
    assert_eq!(fx.engine.check_after_turn(&thread.id, false).unwrap(), None);
    assert!(
        fx.engine
            .check_after_turn(&thread.id, true)
            .unwrap()
            .is_some()
    );
}
