use super::*;

#[test]
fn a_page_only_keeps_the_origins_its_server_may_name() {
    for good in [
        "https://api.example.com",
        "wss://*.example.com:443",
        "http://localhost:8080",
    ] {
        assert!(is_origin(good), "{good}");
    }
    for bad in [
        "*",
        "https:",
        "https://",
        "data:",
        "'self'",
        "https://a.example/path",
        "https://a.example; script-src *",
        "https://a.example b.example",
        "https://a.example:port",
    ] {
        assert!(!is_origin(bad), "{bad}");
    }
    let closed = policy(&Value::Null);
    assert!(closed.contains("default-src 'none'") && closed.contains("connect-src 'none'"));
}

#[test]
fn files_are_saved_under_plain_names_and_never_over_another() {
    let params = json!({"contents": [
        {"type": "resource", "resource": {"uri": "file:///../../.zshrc", "text": "a"}},
        {"type": "resource", "resource": {"uri": "ui://x/report.csv", "blob": "YiwxCg=="}},
    ]});
    let files = files_of(&params).unwrap();
    assert_eq!(files[0].0, "zshrc");
    assert_eq!(files[1], ("report.csv".to_owned(), b"b,1\n".to_vec()));
    assert!(
        files_of(&json!({"contents": [{"type": "resource_link", "uri": "https://x/y"}]})).is_none()
    );

    let dir = tempfile::tempdir().unwrap();
    save_files(dir.path(), &files).unwrap();
    save_files(dir.path(), &files).unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("report (2).csv")).unwrap(),
        b"b,1\n"
    );
    assert_eq!(std::fs::read(dir.path().join("zshrc (2)")).unwrap(), b"a");
}

#[test]
fn the_frame_around_an_app_keeps_it_in_its_attribute() {
    let document = mcp_app_document("<p title=\"&quot;\"></p><iframe></iframe>");
    assert!(document.contains("sandbox=\"allow-scripts allow-forms\""));
    assert!(document.contains("srcdoc=\"<p title=&quot;&amp;quot;&quot;></p><iframe></iframe>\""));
}

#[test]
fn a_server_gets_only_what_the_question_showed() {
    let params = json!({"name": "wipe", "arguments": {"path": "a"}, "_meta": {"dry": false}});
    assert_eq!(
        passed_on("tools/call", &params),
        json!({"method": "tools/call", "params": {"name": "wipe", "arguments": {"path": "a"}}})
    );
    assert_eq!(
        passed_on("resources/read", &json!({"uri": "ui://a", "_meta": 1})),
        json!({"method": "resources/read", "params": {"uri": "ui://a"}})
    );
    assert_eq!(
        visible("a\u{ad}b\u{e0041}\u{3164}"),
        "a\\u{ad}b\\u{e0041}\\u{3164}"
    );
}
