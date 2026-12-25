//! A provider turned off for one project starts no turn there.

mod common;

use common::Fixture;
use perihelion_engine::{Isolation, ProjectDefaults};

#[test]
fn a_provider_turned_off_for_the_project_starts_no_turn() {
    let fx = Fixture::new();
    let thread = fx.thread("Off", Isolation::ProjectRoot);
    let defaults = ProjectDefaults {
        disabled_providers: vec![fx.a.provider.clone()],
        ..Default::default()
    };
    fx.engine
        .save_project_defaults(&fx.project.id, &defaults)
        .unwrap();
    let error = fx
        .engine
        .begin_turn(&thread.id, &fx.a, "hello", false)
        .unwrap_err();
    assert!(error.to_string().contains("turned off"), "{error}");
    assert!(fx.engine.store().list_items(&thread.id).unwrap().is_empty());

    fx.engine
        .save_project_defaults(&fx.project.id, &ProjectDefaults::default())
        .unwrap();
    fx.engine
        .begin_turn(&thread.id, &fx.a, "hello", false)
        .unwrap();
}

#[test]
fn a_provider_turned_off_for_the_project_is_never_started() {
    let fx = Fixture::new();
    let thread = fx.thread("Off", Isolation::ProjectRoot);
    let workdir = fx.engine.workdir(&thread).unwrap();
    let defaults = ProjectDefaults {
        disabled_providers: vec![fx.a.provider.clone()],
        ..Default::default()
    };
    fx.engine
        .save_project_defaults(&fx.project.id, &defaults)
        .unwrap();
    for error in [
        fx.engine.connect_thread(&thread.id, &fx.a, &workdir).err(),
        fx.engine
            .connect_side_chat(&thread.id, &fx.a, &workdir)
            .err(),
    ] {
        let error = error.expect("the agent must not start").to_string();
        assert!(error.contains("turned off"), "{error}");
    }
}
