//! Search and paged reads of item text.

mod common;

use common::Fixture;
use perihelion_core::{Item, ItemId, ItemKind, ItemStatus, now_ms};
use perihelion_engine::Isolation;

fn stored_item(fx: &Fixture, thread: &perihelion_core::Thread, text: &str) -> Item {
    let item = Item {
        id: ItemId::generate(),
        thread_id: thread.id.clone(),
        run_id: None,
        run_ordinal: 0,
        session_id: None,
        kind: ItemKind::AssistantMessage,
        text: text.to_owned(),
        detail: None,
        status: ItemStatus::Completed,
        run_status: None,
        created_at: now_ms(),
    };
    fx.engine.store().insert_item(&item).unwrap();
    item
}

#[test]
fn thread_read_pages_multibyte_text_on_character_boundaries() {
    let fx = Fixture::new();
    let thread = fx.thread("Read", Isolation::ProjectRoot);
    let text = "héllo wörld — 日本語のテキスト 🎉🎉 end";
    let item = stored_item(&fx, &thread, text);

    for max_chars in [1, 2, 3, 5, 7, 100] {
        let mut offset = 0;
        let mut collected = String::new();
        let mut pages = 0;
        loop {
            let chunk = fx
                .engine
                .thread_read(&thread.id, &item.id, max_chars, offset)
                .unwrap();
            assert!(chunk.text.chars().count() <= max_chars);
            assert!(!chunk.text.is_empty());
            collected.push_str(&chunk.text);
            pages += 1;
            assert!(pages < 100);
            match chunk.next_text_offset {
                Some(next) => {
                    assert!(text.is_char_boundary(next), "{next} splits a character");
                    assert_eq!(next, offset + chunk.text.len());
                    offset = next;
                }
                None => break,
            }
        }
        assert_eq!(collected, text, "max_chars = {max_chars}");
        assert_eq!(pages, text.chars().count().div_ceil(max_chars));
    }
}

#[test]
fn thread_read_refuses_items_of_other_threads_and_unknown_items() {
    let fx = Fixture::new();
    let one = fx.thread("One", Isolation::ProjectRoot);
    let two = fx.thread("Two", Isolation::ProjectRoot);
    let item = stored_item(&fx, &one, "secret of thread one");
    assert!(fx.engine.thread_read(&one.id, &item.id, 10, 0).is_ok());
    assert!(matches!(
        fx.engine.thread_read(&two.id, &item.id, 10, 0),
        Err(perihelion_engine::Error::NotFound { .. })
    ));
    assert!(
        fx.engine
            .thread_read(&one.id, &ItemId::generate(), 10, 0)
            .is_err()
    );
}

#[test]
fn search_finds_items_recorded_from_a_turn() {
    let fx = Fixture::new();
    let thread = fx.thread("Search", Isolation::ProjectRoot);
    let mut driver = fx.driver();
    driver.turn(&thread, &fx.a, "remember the zebra crossing question");

    // The mock agent quotes the prompt back, so its reply matches as well.
    let hits = fx.engine.search("zebra", 10).unwrap();
    let hit = hits
        .iter()
        .find(|hit| hit.item.kind == ItemKind::UserMessage)
        .expect("the user's message is found");
    assert_eq!(hit.item.thread_id, thread.id);
    assert!(
        hit.snippet.contains("<mark>zebra</mark>"),
        "{}",
        hit.snippet
    );
    assert!(hits.iter().all(|hit| hit.item.thread_id == thread.id));

    let hits = fx.engine.search("mock agent", 10).unwrap();
    assert!(
        hits.iter()
            .any(|h| h.item.kind == ItemKind::AssistantMessage)
    );
    assert_eq!(fx.engine.search("mock agent", 1).unwrap().len(), 1);
    assert!(fx.engine.search("qwertyuiop", 10).unwrap().is_empty());
    assert!(fx.engine.search("", 10).unwrap().is_empty());
}
