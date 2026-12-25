//! Visual replies: an agent publishes a page through Perihelion's MCP server.

mod common;

use common::Fixture;
use perihelion_acp::AgentEvent;
use perihelion_core::{ItemKind, Thread};
use perihelion_engine::{ChatProgress, Isolation, RuntimeMode, html_render_of, serve_mcp_as};
use serde_json::{Value, json};

fn call(fx: &Fixture, chat: &Thread, arguments: Value) -> (bool, String) {
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "html_render", "arguments": arguments}});
    let mut output = Vec::new();
    serve_mcp_as(
        &fx.engine,
        &fx.project_dir,
        Some(&chat.id),
        format!("{request}\n").as_bytes(),
        &mut output,
    )
    .unwrap();
    let reply: Value = serde_json::from_slice(&output).unwrap();
    let result = &reply["result"];
    (
        result["isError"].as_bool().unwrap_or(false),
        result["content"][0]["text"].as_str().unwrap().to_owned(),
    )
}

const PAGE: &str = "<!doctype html><html><head><style>p{height:40px}</style></head>\
    <body><h1>Sales</h1><p>Up &amp; to the right</p><script>var hidden = 1;</script></body></html>";

#[test]
fn a_page_joins_the_running_turn_and_follows_its_chat() {
    let fx = Fixture::new();
    let chat = fx.thread("Chart", Isolation::ProjectRoot);
    let args = json!({"html": PAGE, "title": "Sales", "height": 5000});

    let (failed, said) = call(&fx, &chat, args.clone());
    assert!(
        failed && said.contains("while the chat's turn is running"),
        "{said}"
    );

    let plan = fx
        .engine
        .begin_turn(&chat.id, &fx.a, "show me a chart", false)
        .unwrap();
    let mut recorder = fx.engine.recorder(&plan);
    let (failed, said) = call(&fx, &chat, args);
    assert!(!failed, "{said}");

    let changes = recorder.apply(&AgentEvent::PromptFinished {
        session_id: "native".into(),
        stop_reason: "end_turn".into(),
    });
    let shown: Vec<_> = changes
        .iter()
        .filter(|change| html_render_of(&change.item).is_some())
        .collect();
    assert_eq!(shown.len(), 1);
    let item = &shown[0].item;
    assert!(shown[0].created);
    assert_eq!(item.kind, ItemKind::AssistantMessage);
    // The height is held within T3 Code's bounds; scripts are not text.
    assert_eq!(html_render_of(item).unwrap().height, 2000);
    assert_eq!(item.text, "Visual: Sales\nSales\nUp & to the right");
    let page = |id| fx.engine.html_render_page(id).unwrap();
    assert_eq!(page(&item.id).as_deref(), Some(PAGE));

    let fork = fx.engine.fork_thread(&chat.id, None, "Fork").unwrap();
    let copy = fx.engine.thread_view(&fork.id).unwrap().items;
    let copy = copy.iter().find(|i| html_render_of(i).is_some()).unwrap();
    assert_ne!(copy.id, item.id);
    assert_eq!(page(&copy.id).as_deref(), Some(PAGE));

    let child = fx
        .engine
        .fork_thread(&chat.id, Some(&plan.new_items[0].id), "Child")
        .unwrap();
    let plan = fx
        .engine
        .begin_turn(&child.id, &fx.a, "one more", false)
        .unwrap();
    let mut recorder = fx.engine.recorder(&plan);
    assert!(
        !call(
            &fx,
            &child,
            json!({"html": PAGE, "title": "More", "height": 90})
        )
        .0
    );
    recorder.finish_if_needed();
    fx.engine.merge_back(&child.id).unwrap();
    let merged = fx.engine.thread_view(&chat.id).unwrap().items;
    let merged = merged
        .iter()
        .find(|i| html_render_of(i).is_some_and(|render| render.title == "More"))
        .unwrap();
    assert_eq!(page(&merged.id).as_deref(), Some(PAGE));

    let item = item.id.clone();
    fx.engine.delete_thread(&chat.id, false).unwrap();
    assert_eq!(page(&item), None);
}

#[test]
fn what_a_page_may_not_be_is_refused() {
    let fx = Fixture::new();
    let chat = fx.thread("Chart", Isolation::ProjectRoot);
    fx.engine
        .set_chat_runtime_mode(&chat.id, RuntimeMode::ApprovalRequired)
        .unwrap();
    let _plan = fx
        .engine
        .begin_turn(&chat.id, &fx.a, "show me", false)
        .unwrap();
    let refused = |arguments: Value| {
        let (failed, said) = call(&fx, &chat, arguments);
        assert!(failed, "{said}");
        said
    };
    let page = fx.project_dir.join("page.html");
    std::fs::write(&page, PAGE).unwrap();
    let path = page.to_str().unwrap();
    assert!(refused(json!({"path": path, "title": "t", "height": 100})).contains("full-access"));
    assert!(refused(json!({"title": "t", "height": 100})).contains("exactly one"));
    assert!(refused(json!({"html": PAGE, "height": 100})).contains("title"));
    let tall = "<style>body{min-height:100vh}</style>";
    assert!(refused(json!({"html": tall, "title": "t", "height": 100})).contains("100vh"));
    let image = "<img src='/etc/passwd.png'>";
    assert!(refused(json!({"html": image, "title": "t", "height": 100})).contains("data: URIs"));

    fx.engine
        .set_chat_runtime_mode(&chat.id, RuntimeMode::FullAccess)
        .unwrap();
    assert!(
        !call(
            &fx,
            &chat,
            json!({"path": path, "title": "t", "height": 100})
        )
        .0
    );
    // Neither a secret under another name nor Perihelion's own files are pages.
    let secret = fx.project_dir.join("secret.html");
    std::fs::write(&secret, "TOKEN=abc").unwrap();
    assert!(
        refused(json!({"path": secret.to_str(), "title": "t", "height": 100}))
            .contains("not a readable HTML document")
    );
    std::fs::create_dir_all(&fx.data_dir).unwrap();
    let own = fx.data_dir.join("own.html");
    std::fs::write(&own, PAGE).unwrap();
    assert!(
        refused(json!({"path": own.to_str(), "title": "t", "height": 100}))
            .contains("not a readable HTML document")
    );
    // A renamed secret is not copied in as an image.
    let fake = fx.project_dir.join("fake.png");
    std::fs::write(&fake, "TOKEN=abc").unwrap();
    let html = format!("<img src=\"{}\">", fake.display());
    assert!(
        refused(json!({"html": html, "title": "t", "height": 100})).contains("could not be read")
    );
}

#[test]
fn the_words_of_a_page_are_not_the_agents() {
    let fx = Fixture::new();
    let chat = fx.thread("Limits", Isolation::ProjectRoot);
    let plan = fx
        .engine
        .begin_turn(&chat.id, &fx.a, "chart the limits", false)
        .unwrap();
    let mut recorder = fx.engine.recorder(&plan);
    let page = "<!doctype html><p>Claude AI usage limit reached|1700003600</p>";
    let (failed, said) = call(
        &fx,
        &chat,
        json!({"html": page, "title": "Limits", "height": 200}),
    );
    assert!(!failed, "{said}");
    recorder.apply(&AgentEvent::PromptFinished {
        session_id: "native".into(),
        stop_reason: "end_turn".into(),
    });
    assert!(fx.engine.usage_limit_hit(&chat.id).unwrap().is_none());
    assert!(matches!(
        fx.engine.chat_progress(&chat.id).unwrap(),
        ChatProgress::Done { reply: None, .. }
    ));
}
