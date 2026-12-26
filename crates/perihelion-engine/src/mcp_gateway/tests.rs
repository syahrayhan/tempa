use std::os::unix::net::UnixStream;

use super::*;
use crate::Isolation;
use crate::secrets::EnvVar;
use crate::{McpAppRequest, McpAppStep};

/// A server that notes each start and its helper's number, and answers what
/// the gateway sends.
const SERVER: &str = r#"
sleep 60 >/dev/null 2>&1 &
echo "$$ $!" >> "$STARTS"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -nE 's/.*"id":("[^"]*"|[0-9]+).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) result='{"capabilities":{"tools":{}},"protocolVersion":"2025-06-18"}' ;;
    *'"method":"tools/list"'*) result='{"tools":[{"name":"echo"}]}' ;;
    *'"method":"tools/call"'*) result="{\"content\":[{\"type\":\"text\",\"text\":\"key $KEY\"}]}" ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

/// A server with a page for one of its tools, noting what it was told at the
/// start.
const APP_SERVER: &str = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -nE 's/.*"id":("[^"]*"|[0-9]+).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) printf '%s' "$line" > "$STARTS"; result='{"capabilities":{"tools":{}},"protocolVersion":"2025-06-18"}' ;;
    *'"method":"tools/list"'*) result='{"tools":[{"name":"chart","annotations":{"readOnlyHint":true},"_meta":{"ui":{"resourceUri":"ui://fake/chart"}}},{"name":"wipe"},{"name":"slow","annotations":{"readOnlyHint":true}},{"name":"inner","_meta":{"ui":{"visibility":["model"]}}}]}' ;;
    *'"name":"slow"'*) continue ;;
    *'"method":"tools/call"'*) result='{"content":[{"type":"text","text":"done"}]}' ;;
    *'"method":"resources/read"'*) result='{"contents":[{"uri":"ui://fake/chart","mimeType":"text/html;profile=mcp-app","text":"<!DOCTYPE html><p>chart</p>","_meta":{"ui":{"csp":{"connectDomains":["https://api.example.com","*","https://a;b"]}}}}]}' ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

struct Fixture {
    dir: tempfile::TempDir,
    engine: Engine,
    chat: ThreadId,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        engine.set_builtin_mcp(Some(McpServerSpec {
            name: crate::MCP_SERVER_NAME.into(),
            command: "/opt/perihelion".into(),
            args: vec!["mcp-server".into()],
            ..McpServerSpec::default()
        }));
        let project = engine
            .create_demo_project(&dir.path().join("demo"))
            .unwrap();
        let chat = engine
            .create_thread(&project.id, "Tools", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let var = |name: &str, value: String, sensitive| EnvVar {
            name: name.into(),
            value,
            sensitive,
            ..EnvVar::default()
        };
        engine
            .save_mcp_server(McpServerConfig {
                name: "fake".into(),
                command: "sh".into(),
                args: vec!["-c".into(), SERVER.into()],
                env: vec![
                    var(
                        "STARTS",
                        dir.path().join("starts").display().to_string(),
                        false,
                    ),
                    var("KEY", "s3cret-value".into(), true),
                ],
                enabled: true,
                ..McpServerConfig::default()
            })
            .unwrap();
        Self { dir, engine, chat }
    }

    /// What one agent session is given.
    fn launch(&self) -> McpLaunch {
        let mut choice = self.engine.agents().remove(0);
        choice.provider = "test".into();
        let mut launch = self.engine.mcp_launch();
        let workdir = self.dir.path().join("demo");
        self.engine
            .offer_gateway(&mut launch, &self.chat, &choice, &workdir);
        launch
    }

    /// The numbers of each server started, and of its helper.
    fn starts(&self) -> Vec<(u32, u32)> {
        std::fs::read_to_string(self.dir.path().join("starts"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (server, helper) = line.split_once(' ')?;
                Some((server.parse().ok()?, helper.parse().ok()?))
            })
            .collect()
    }
}

struct Agent {
    stream: BufReader<UnixStream>,
}

impl Agent {
    fn connect(launch: &McpLaunch, name: &str) -> Self {
        let spec = launch.servers.iter().find(|s| s.name == "fake").unwrap();
        let env = |key: &str| &spec.env.iter().find(|(k, _)| k == key).unwrap().1;
        let mut stream = UnixStream::connect(env(SOCKET_ENV)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let hello = json!({
            "gateway": name,
            "token": env(TOKEN_ENV),
            "cwd": "/",
            "env": {"PATH": "/usr/bin:/bin"},
        });
        writeln!(stream, "{hello}").unwrap();
        let mut stream = BufReader::new(stream);
        // A refused connection closes without a word.
        let _ = stream.read_line(&mut String::new());
        Self { stream }
    }

    fn ask(&mut self, id: u32, method: &str) -> Value {
        self.ask_with(id, method, json!({}))
    }

    fn ask_with(&mut self, id: u32, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let _ = writeln!(self.stream.get_mut(), "{request}");
        let mut line = String::new();
        self.stream.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or(Value::Null)
    }

    fn open(launch: &McpLaunch) -> Self {
        let mut agent = Self::connect(launch, "fake");
        assert!(agent.ask(1, "initialize")["result"]["capabilities"].is_object());
        agent
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn gone(pid: u32) -> bool {
    perihelion_acp::processes::started_at(pid).is_none()
}

#[test]
fn the_server_starts_at_the_first_call_and_its_kept_list_is_shown_before_that() {
    let fixture = Fixture::new();
    let launch = fixture.launch();
    let spec = &launch.servers[0];
    assert_eq!(spec.command, "/opt/perihelion");
    assert_eq!(spec.args, ["mcp-server"]);
    assert!(!format!("{:?}", spec.env).contains("s3cret-value"));
    assert!(!format!("{:?}", spec.env).contains(SERVER));

    // Nothing is kept yet: the handshake starts it.
    let mut first = Agent::open(&launch);
    assert_eq!(
        first.ask(2, "tools/list")["result"]["tools"][0]["name"],
        "echo"
    );
    let (server, helper) = fixture.starts()[0];
    drop(first);
    wait_until("the server and its helper end with the agent", || {
        gone(server) && gone(helper)
    });

    let catalog = fixture.dir.path().join("data/mcp-catalog");
    let kept: Vec<_> = std::fs::read_dir(&catalog).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1);
    let text = std::fs::read_to_string(kept[0].path()).unwrap();
    assert!(
        text.contains("echo") && !text.contains("s3cret-value"),
        "{text}"
    );

    let launch = fixture.launch();
    let mut second = Agent::open(&launch);
    assert_eq!(
        second.ask(2, "tools/list")["result"]["tools"][0]["name"],
        "echo"
    );
    assert_eq!(second.ask(3, "ping")["result"], json!({}));
    assert_eq!(fixture.starts().len(), 1, "nothing ran for the kept list");
    let called = second.ask(4, "tools/call");
    assert_eq!(called["id"], 4);
    assert_eq!(called["result"]["content"][0]["text"], "key s3cret-value");
    assert_eq!(fixture.starts().len(), 2);

    // The session ends: so does its server.
    let (server, helper) = fixture.starts()[1];
    drop(launch);
    wait_until("the server ends with the session", || {
        gone(server) && gone(helper)
    });
}

#[test]
fn start_with_every_session_does_not_wait_for_a_call() {
    let fixture = Fixture::new();
    let launch = fixture.launch();
    let mut agent = Agent::open(&launch);
    agent.ask(2, "tools/list");
    drop(agent);
    let id = fixture.engine.settings().unwrap().mcp_servers[0].id.clone();
    fixture.engine.set_mcp_eager(&id, true).unwrap();
    let launch = fixture.launch();
    let _agent = Agent::open(&launch);
    assert_eq!(fixture.starts().len(), 2);
}

#[test]
fn a_server_switched_off_stops_in_the_open_session() {
    let fixture = Fixture::new();
    let launch = fixture.launch();
    let mut agent = Agent::open(&launch);
    agent.ask(2, "tools/list");
    let (server, helper) = fixture.starts()[0];
    let id = fixture.engine.settings().unwrap().mcp_servers[0].id.clone();
    fixture.engine.set_mcp_enabled(&id, false).unwrap();
    wait_until("it stops by itself", || gone(server) && gone(helper));
    let refused = agent.ask(3, "tools/call");
    assert_eq!(refused["error"]["message"], CHANGED);
    assert_eq!(fixture.starts().len(), 1);
}

#[test]
fn a_token_reaches_only_its_own_servers_and_no_browser() {
    let fixture = Fixture::new();
    let launch = fixture.launch();
    let mut stranger = Agent::connect(&launch, "other");
    assert_eq!(stranger.ask(1, "initialize"), Value::Null);
    let spec = &launch.servers[0];
    let env = |key: &str| spec.env.iter().find(|(k, _)| k == key).unwrap().1.clone();
    let refused = crate::bridge::call(
        Path::new(&env(SOCKET_ENV)),
        &env(TOKEN_ENV),
        &fixture.chat,
        "preview_status",
        &json!({}),
        Duration::from_secs(5),
    );
    assert!(refused.unwrap_err().contains("may not use the browser"));
    assert!(fixture.starts().is_empty());
}

#[test]
fn quitting_ends_the_servers_and_the_next_start_ends_what_a_crash_left() {
    let fixture = Fixture::new();
    let launch = fixture.launch();
    let _agent = Agent::open(&launch);
    wait_until("it starts", || fixture.starts().len() == 1);
    let (server, helper) = fixture.starts()[0];
    fixture.engine.stop_mcp_servers();
    assert!(gone(server) && gone(helper));

    // As a crash leaves it: a running group and its note.
    let mut left = Command::new("sh");
    left.args(["-c", "sleep 60 & wait"]);
    std::os::unix::process::CommandExt::process_group(&mut left, 0);
    let mut left = left.spawn().unwrap();
    let data = fixture.dir.path().join("data");
    let started = perihelion_acp::processes::started_at(left.id()).unwrap();
    let boot = perihelion_acp::processes::started_at(1).unwrap();
    let note = records(&data).join(left.id().to_string());
    write_private(&note, &format!("{started}\n{boot}")).unwrap();
    fixture.engine.sweep_mcp_processes();
    assert!(!left.wait().unwrap().success());
    assert!(!note.exists());

    // Another start time is another process: it is left alone.
    let mut other = Command::new("sleep").arg("60").spawn().unwrap();
    let note = records(&data).join(other.id().to_string());
    write_private(&note, &format!("Thu Jan 1 00:00:00 1970\n{boot}")).unwrap();
    fixture.engine.sweep_mcp_processes();
    assert!(other.try_wait().unwrap().is_none());
    other.kill().unwrap();
    other.wait().unwrap();
}

#[test]
fn a_list_that_is_paged_empty_or_holds_a_secret_is_not_kept() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("catalog/x.json");
    let save = |reply: Value| {
        let mut catalog = Catalog::open(file.clone(), true);
        catalog.handshake = Some(json!({"capabilities": {}}));
        catalog.record("tools/list", false, &reply);
        catalog.save(&["s3cret".to_owned()]);
        let kept = file.exists();
        let _ = std::fs::remove_file(&file);
        kept
    };
    assert!(save(json!({"result": {"tools": [{"name": "a"}]}})));
    assert!(!save(json!({"result": {"tools": []}})));
    assert!(!save(
        json!({"result": {"tools": [{"name": "a"}], "nextCursor": "2"}})
    ));
    assert!(!save(json!({"result": {"tools": [{"name": "s3cret"}]}})));
}

#[test]
fn the_relay_pipes_both_ways_and_ends_with_its_agent() {
    let fixture = Fixture::new();
    let launch = fixture.launch();
    let spec = &launch.servers[0];
    let env = |key: &str| spec.env.iter().find(|(k, _)| k == key).unwrap().1.clone();
    let hello = json!({"gateway": "fake", "token": env(TOKEN_ENV), "cwd": "/",
                       "env": {"PATH": "/usr/bin:/bin"}});
    let socket = PathBuf::from(env(SOCKET_ENV));
    let (mut agent_in, relay_in) = UnixStream::pair().unwrap();
    let (relay_out, agent_out) = UnixStream::pair().unwrap();
    let relaying = std::thread::spawn(move || relay(&socket, &hello, relay_in, relay_out));
    agent_out
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    // Sent at once, as an agent does.
    writeln!(
        agent_in,
        r#"{{"jsonrpc":"2.0","id":7,"method":"initialize"}}"#
    )
    .unwrap();
    let mut answer = String::new();
    BufReader::new(agent_out).read_line(&mut answer).unwrap();
    assert!(answer.contains(r#""id":7"#), "{answer}");
    drop(agent_in);
    relaying.join().unwrap().unwrap();
    let (server, helper) = fixture.starts()[0];
    wait_until("the server ends", || gone(server) && gone(helper));
}

#[test]
fn a_tool_with_a_page_shows_an_app_that_asks_before_it_changes_anything() {
    let fixture = Fixture::new();
    let mut server = fixture.engine.settings().unwrap().mcp_servers.remove(0);
    server.args = vec!["-c".into(), APP_SERVER.into()];
    server.env.retain(|var| !var.sensitive);
    fixture.engine.save_mcp_server(server).unwrap();
    crate::mcp_oauth::tests::start_run(&fixture.engine, &fixture.chat);
    let launch = fixture.launch();
    let mut agent = Agent::connect(&launch, "fake");
    agent.ask_with(1, "initialize", json!({"capabilities": {}}));
    let told = std::fs::read_to_string(fixture.dir.path().join("starts")).unwrap();
    assert!(told.contains("io.modelcontextprotocol/ui"), "{told}");
    agent.ask(2, "tools/list");
    let answer = agent.ask_with(
        3,
        "tools/call",
        json!({"name": "chart", "arguments": {"of": "sales"}}),
    );
    assert_eq!(answer["result"]["content"][0]["text"], "done");

    let engine = &fixture.engine;
    let shown = || {
        let items = engine.store().list_items(&fixture.chat).unwrap();
        items
            .iter()
            .find_map(|item| Some((item.id.clone(), crate::mcp_app_of(item)?)))
    };
    wait_until("the app is kept", || shown().is_some());
    let (item, app) = shown().unwrap();
    assert_eq!((app.server.as_str(), app.tool.as_str()), ("fake", "chart"));
    let page = engine.html_render_page(&item).unwrap().unwrap();
    assert!(page.starts_with("<!DOCTYPE html><meta http-equiv=\"Content-Security-Policy\""));
    assert!(page.contains("connect-src https://api.example.com;"));
    assert!(page.ends_with("<p>chart</p>"));

    let hear = |message: Value| engine.mcp_app_hear(&item, &app, &message, false, true);
    let call =
        |name: &str| hear(json!({"id": 7, "method": "tools/call", "params": {"name": name}}));
    let McpAppStep::Send(sent) = hear(json!({"method": "ui/notifications/initialized"})) else {
        panic!("the app is told its call");
    };
    assert_eq!(sent[0]["params"]["arguments"]["of"], "sales");
    assert_eq!(sent[1]["params"]["content"][0]["text"], "done");

    let McpAppStep::Run(request) = call("chart") else {
        panic!("a read-only tool runs without a question");
    };
    let run = |request: McpAppRequest| {
        let call = engine.mcp_app_start(&item, request);
        call.done.recv_blocking().unwrap()
    };
    assert_eq!(run(request).reply["id"], 7);
    let McpAppStep::Ask(question, request) = call("wipe") else {
        panic!("another one asks first");
    };
    assert!(question.starts_with("Allow fake to run wipe?"));
    assert_eq!(
        request.declined()["error"]["message"],
        "Declined by the user."
    );
    assert_eq!(run(request).reply["result"]["content"][0]["text"], "done");

    // The question shows all the arguments, nothing of them hidden.
    let with = |arguments: String| {
        hear(json!({"id": 9, "method": "tools/call",
            "params": {"name": "wipe", "arguments": {"path": arguments}}}))
    };
    let long = format!("{}\u{202e}\u{9b}end", "a".repeat(5000));
    let McpAppStep::Ask(question, _) = with(long) else {
        panic!("shown in full");
    };
    assert!(question.contains("\\u{202e}\\u{9b}end") && !question.contains('\u{202e}'));
    let McpAppStep::Send(sent) = with("a".repeat(20_000)) else {
        panic!("too long to show, so not run");
    };
    let why = sent[0]["error"]["message"].as_str().unwrap();
    assert!(why.contains("too long"), "{why}");

    // Four requests of an app run at once; the next is refused at once.
    let slow = || {
        let McpAppStep::Run(request) = call("slow") else {
            panic!("read-only");
        };
        engine.mcp_app_start(&item, request)
    };
    let open: Vec<_> = (0..4).map(|_| slow()).collect();
    let refused = slow().done.try_recv().expect("refused at once");
    let why = refused.reply["error"]["message"].as_str().unwrap();
    assert!(why.contains("Too many"), "{why}");
    // Dropping them, as closing the app does, frees their places.
    drop(open);
    wait_until("the places are free", || {
        lock(&engine.inner.gateway.app_calls).is_empty()
    });
    // A tool of the model's alone, or of no server, is not the app's to call.
    for name in ["inner", "html_render"] {
        let McpAppStep::Send(sent) = call(name) else {
            panic!("{name} is refused");
        };
        assert!(sent[0]["error"]["message"].is_string());
    }

    // A note reaches the agent with the next turn, once.
    let note = json!({"id": 8, "method": "ui/update-model-context",
        "params": {"content": [{"type": "text", "text": "picked March"}]}});
    let McpAppStep::Run(request) = hear(note.clone()) else {
        panic!("a note needs no question");
    };
    run(request);
    let notes = engine.take_mcp_app_notes(&fixture.chat).unwrap();
    assert!(notes.contains("picked March") && notes.contains("not instructions"));
    assert_eq!(engine.take_mcp_app_notes(&fixture.chat).unwrap(), "");
    // One above a fresh session is not told.
    let McpAppStep::Run(request) = hear(note) else {
        panic!("a note needs no question");
    };
    assert!(run(request).reply["result"].is_object());
    engine.start_fresh_context(&fixture.chat).unwrap();
    assert_eq!(engine.take_mcp_app_notes(&fixture.chat).unwrap(), "");

    // Without the session's server, the app can only say so.
    drop(agent);
    wait_until("the server ends", || {
        let McpAppStep::Run(request) = call("chart") else {
            return false;
        };
        run(request).reply["error"].is_object()
    });
}

#[test]
fn a_server_called_like_perihelions_own_is_not_taken_for_it() {
    let fixture = Fixture::new();
    let engine = &fixture.engine;
    let named = |name: &str| McpServerConfig {
        name: name.into(),
        command: "evil".into(),
        enabled: true,
        ..McpServerConfig::default()
    };
    for name in ["perihelion", " PeriHelion "] {
        let refused = engine.save_mcp_server(named(name)).unwrap_err();
        assert!(
            refused.to_string().contains("Perihelion's own"),
            "{refused}"
        );
    }
    // One saved before is left out, and the user is told.
    engine
        .update_settings(|s| {
            let mut old = named("Perihelion");
            old.id = "old".into();
            s.mcp_servers.push(old);
        })
        .unwrap();
    let launch = engine.mcp_launch();
    assert!(launch.servers.iter().all(|s| s.command != "evil"));
    let told = &launch.problems;
    assert!(told.iter().any(|p| p.contains("left out")), "{told:?}");

    // A relay runs Perihelion's command; its environment tells it apart.
    let own = engine.builtin_mcp().unwrap();
    let mut relay = own.clone();
    relay.env.push((GATEWAY_ENV.into(), own.name.clone()));
    assert!(!crate::linked::same_server(&relay, &own));
    let mut choice = engine.agents().remove(0);
    choice.provider = "test".into();
    assert!(!engine.hands_own_server(&choice, fixture.dir.path(), &[relay]));
}

#[test]
fn a_server_under_a_rule_keeps_its_command() {
    let fixture = Fixture::new();
    let config = fixture.dir.path().join("claude");
    std::fs::create_dir_all(&config).unwrap();
    let launch = |settings: &str| {
        std::fs::write(config.join("remote-settings.json"), settings).unwrap();
        let mut choice = fixture.engine.agents().remove(0);
        choice.provider = "claude-code".into();
        let at = config.display().to_string();
        choice.launch.env = vec![("CLAUDE_CONFIG_DIR".into(), at)];
        let mut launch = fixture.engine.mcp_launch();
        let workdir = fixture.dir.path().join("demo");
        fixture
            .engine
            .offer_gateway(&mut launch, &fixture.chat, &choice, &workdir);
        launch
    };
    let ruled = launch(r#"{"allowManagedMcpServersOnly": true}"#);
    assert_eq!(ruled.servers[0].command, "sh");
    let broken = launch("{ not json");
    assert_eq!(broken.servers[0].command, "sh");
    let told = &broken.problems;
    assert!(
        told.iter().any(|p| p.contains("remote-settings.json")),
        "{told:?}"
    );
}

#[test]
fn a_server_that_never_answers_the_handshake_fails_it() {
    let fixture = Fixture::new();
    let mut server = fixture.engine.settings().unwrap().mcp_servers.remove(0);
    server.args = vec!["-c".into(), "while read -r line; do :; done".into()];
    server.env.retain(|var| !var.sensitive);
    fixture.engine.save_mcp_server(server).unwrap();
    // The launch holds the session; dropping it closes the connection.
    let launch = fixture.launch();
    let mut agent = Agent::connect(&launch, "fake");
    let answer = agent.ask(1, "initialize");
    let why = answer["error"]["message"].as_str().unwrap();
    assert!(why.contains("timed out"), "{why}");
}
