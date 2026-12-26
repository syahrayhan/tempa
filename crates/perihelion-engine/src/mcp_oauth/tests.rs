use std::collections::HashMap;
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

use perihelion_core::{
    ProviderSession, ProviderSessionId, Run, RunId, RunStatus, ThreadId, now_ms,
};
use serde_json::{Value, json};
use url::Url;

use super::*;
use crate::Isolation;
use crate::secrets::EnvVar;
use crate::settings::McpOauthClient;
use perihelion_acp::McpServerSpec;

/// What the fake server saw and how it should behave.
#[derive(Default)]
pub(crate) struct Seen {
    /// Path, `Authorization` header and body of each request.
    pub requests: Vec<(String, String, String)>,
    /// The token the MCP endpoint takes now.
    pub token: String,
    issued: u32,
    challenge: String,
    redirect: bool,
}

/// An OAuth server and an MCP server behind it, on one loopback port.
pub(crate) struct Fake {
    pub base: String,
    pub seen: Arc<Mutex<Seen>>,
}

impl Fake {
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (shared, at) = (seen.clone(), base.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (shared, at) = (shared.clone(), at.clone());
                std::thread::spawn(move || answer(stream, &at, &shared));
            }
        });
        Self { base, seen }
    }

    pub(crate) fn server(&self) -> McpServerConfig {
        McpServerConfig {
            name: "docs".into(),
            url: format!("{}/mcp", self.base),
            enabled: true,
            ..McpServerConfig::default()
        }
    }

    fn requests(&self, path: &str) -> Vec<(String, String, String)> {
        let seen = self.seen.lock().unwrap();
        seen.requests
            .iter()
            .filter(|(p, _, _)| p == path)
            .cloned()
            .collect()
    }

    /// Plays the browser: the user agrees, and the answer comes back.
    pub(crate) fn agree(&self, engine: &Engine, attempt: McpSignIn) -> Result<(), String> {
        let page = Url::parse(&attempt.url).unwrap();
        let query: HashMap<_, _> = page.query_pairs().into_owned().collect();
        self.seen.lock().unwrap().challenge = query["code_challenge"].clone();
        let back = format!(
            "{}?code=abc&state={}",
            query["redirect_uri"], query["state"]
        );
        std::thread::spawn(move || knock(&back));
        engine.finish_mcp_sign_in(attempt)
    }
}

fn knock(address: &str) -> String {
    let url = Url::parse(address).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", url.port().unwrap())).unwrap();
    let target = &address[address.find("/callback").unwrap()..];
    write!(stream, "GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer);
    answer
}

fn answer(mut stream: TcpStream, base: &str, seen: &Mutex<Seen>) {
    let mut input = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let (mut length, mut authorization) = (0, String::new());
    loop {
        line.clear();
        input.read_line(&mut line).unwrap();
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap();
        } else if name.eq_ignore_ascii_case("authorization") {
            authorization = value.trim().to_owned();
        }
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body).unwrap();
    let body = String::from_utf8(body).unwrap();
    let mut seen = seen.lock().unwrap();
    seen.requests
        .push((path.clone(), authorization.clone(), body.clone()));
    let mut headers = String::new();
    let (status, reply) = match path.as_str() {
        "/.well-known/oauth-protected-resource/mcp" => (
            200,
            json!({"resource": format!("{base}/mcp"), "authorization_servers": [base]}),
        ),
        "/.well-known/oauth-authorization-server" => (
            200,
            json!({
                "issuer": base,
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "registration_endpoint": format!("{base}/register"),
            }),
        ),
        "/register" => (201, json!({"client_id": "registered"})),
        "/token" => {
            let fields: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
            let proven = fields.get("code_verifier").is_none_or(|verifier| {
                base64url(&crate::sha256::digest(verifier.as_bytes())) == seen.challenge
            });
            if proven {
                seen.issued += 1;
                seen.token = format!("access-{}", seen.issued);
                (
                    200,
                    json!({"access_token": seen.token, "refresh_token": "refresh-1",
                           "expires_in": 3600}),
                )
            } else {
                (400, json!({"error": "invalid_grant"}))
            }
        }
        "/mcp" if seen.redirect => {
            headers = "Location: http://127.0.0.1:1/elsewhere\r\n".into();
            (302, Value::Null)
        }
        "/mcp" if authorization != format!("Bearer {}", seen.token) || seen.token.is_empty() => {
            (401, Value::Null)
        }
        "/mcp" => {
            let message: Value = serde_json::from_str(&body).unwrap_or_default();
            headers = "Mcp-Session-Id: s1\r\n".into();
            let result = match message["method"].as_str() {
                Some("initialize") => json!({"protocolVersion": "2025-06-18"}),
                Some("tools/call") => json!({"content": [{"type": "text", "text": "found"}]}),
                Some("resources/read") => json!({"contents": [{"uri": "ui://docs/list",
                    "mimeType": "text/html;profile=mcp-app", "text": "<p>docs</p>"}]}),
                _ => json!({"tools": [{"name": "search", "annotations": {"readOnlyHint": true},
                    "_meta": {"ui": {"resourceUri": "ui://docs/list"}}}]}),
            };
            if message.get("id").is_none() {
                (202, Value::Null)
            } else {
                (
                    200,
                    json!({"jsonrpc": "2.0", "id": message["id"], "result": result}),
                )
            }
        }
        _ => (404, Value::Null),
    };
    let reply = if reply.is_null() {
        String::new()
    } else {
        reply.to_string()
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\n\
         Connection: close\r\n\r\n{reply}",
        reply.len()
    );
}

fn engine() -> (tempfile::TempDir, Engine) {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
    (dir, engine)
}

#[test]
fn a_sign_in_keeps_the_tokens_in_the_secret_store_only_and_renews_them() {
    let fake = Fake::start();
    let (dir, engine) = engine();
    engine.save_mcp_server(fake.server()).unwrap();
    let server = engine.settings().unwrap().mcp_servers.remove(0);
    assert!(engine.mcp_needs_sign_in(&server, &[]));
    assert!(!engine.mcp_signed_in(&server));

    engine.dismiss_mcp_sign_in("docs").unwrap();
    let attempt = engine.start_mcp_sign_in(&server).unwrap();
    assert!(
        attempt
            .url
            .starts_with(&format!("{}/authorize?", fake.base))
    );
    fake.agree(&engine, attempt).unwrap();
    assert!(engine.mcp_signed_in(&server));
    assert!(engine.settings().unwrap().dismissed_mcp_sign_ins.is_empty());
    assert_eq!(engine.mcp_token(&server, None).as_deref(), Some("access-1"));

    let settings = serde_json::to_string(&engine.settings().unwrap()).unwrap();
    for word in ["access-1", "refresh-1"] {
        assert!(!settings.contains(word));
        for file in walk(dir.path()) {
            let text = std::fs::read(&file).unwrap();
            assert!(
                !text.windows(word.len()).any(|w| w == word.as_bytes()),
                "{word} is in {}",
                file.display()
            );
        }
    }

    // A refused token is renewed with the refresh token.
    assert_eq!(
        engine.mcp_token(&server, Some("access-1")).as_deref(),
        Some("access-2")
    );
    let renewal = &fake.requests("/token")[1].2;
    assert!(renewal.contains("grant_type=refresh_token&refresh_token=refresh-1"));

    engine.sign_out_mcp(&server).unwrap();
    assert!(!engine.mcp_signed_in(&server));
    assert_eq!(engine.mcp_token(&server, None), None);
}

#[test]
fn a_sign_in_stays_while_another_server_shares_it() {
    let (dir, engine) = engine();
    let [a, b] = ["a", "b"].map(|name| {
        let folder = dir.path().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        engine.add_project(&folder).unwrap().id
    });
    for project in [&a, &b] {
        let server = McpServerConfig {
            name: "docs".into(),
            url: "https://docs.example/mcp".into(),
            enabled: true,
            project: Some(project.to_string()),
            ..McpServerConfig::default()
        };
        engine.save_mcp_server(server).unwrap();
    }
    let of = |project| engine.mcp_project_servers(project).remove(0);
    let grant = json!({
        "access_token": "access", "token_endpoint": "https://docs.example/token",
        "client_id": "id", "issuer": "https://docs.example", "url": "https://docs.example/mcp",
    });
    let theirs = of(&b);
    let account = engine.grant_account(&theirs);
    let secrets = &engine.inner.secrets;
    secrets.set(&account, &grant.to_string()).unwrap();
    assert!(engine.mcp_signed_in(&theirs));

    engine.remove_project(&a).unwrap();
    engine.forget_project_servers(&a).unwrap();
    assert!(engine.mcp_signed_in(&theirs));
    // The last one takes it along.
    engine.remove_mcp_server(&theirs.id).unwrap();
    assert!(!engine.mcp_signed_in(&theirs));
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else if path.is_file() {
            files.push(path);
        }
    }
    files
}

#[test]
fn an_answer_with_another_state_or_issuer_is_not_taken() {
    let fake = Fake::start();
    let (_dir, engine) = engine();
    let server = fake.server();
    let attempt = engine.start_mcp_sign_in(&server).unwrap();
    let page = Url::parse(&attempt.url).unwrap();
    let query: HashMap<_, _> = page.query_pairs().into_owned().collect();
    let back = query["redirect_uri"].clone();
    let state = query["state"].clone();
    let caller = std::thread::spawn(move || {
        let stranger = knock(&format!("{back}?code=abc&state=guessed"));
        let other = knock(&format!(
            "{back}?code=abc&state={state}&iss=https://elsewhere.example"
        ));
        (stranger, other)
    });
    let failed = engine.finish_mcp_sign_in(attempt).unwrap_err();
    let (stranger, _) = caller.join().unwrap();
    assert!(stranger.starts_with("HTTP/1.1 400"));
    assert!(failed.contains("another sign-in server"), "{failed}");
    assert!(fake.requests("/token").is_empty());
    assert!(!engine.mcp_signed_in(&server));
}

#[test]
fn a_token_goes_only_to_an_address_it_may_reach() {
    for refused in [
        "http://example.com/mcp",
        "https://169.254.169.254/latest",
        "https://metadata.google.internal/",
        "https://[fe80::1]/mcp",
        "https://name:word@example.com/mcp",
        "file:///etc/passwd",
    ] {
        assert!(destination(refused).is_none(), "{refused}");
    }
    assert!(destination("http://localhost:9/mcp").is_some());
    assert!(destination("http://127.0.0.1:9/mcp").is_some());
}

#[test]
fn a_secret_of_the_users_client_goes_only_where_it_was_meant_to() {
    let fake = Fake::start();
    let (_dir, engine) = engine();
    let server = McpServerConfig {
        oauth: Some(McpOauthClient {
            client_id: "mine".into(),
            client_secret: vec![EnvVar {
                name: "client_secret".into(),
                value: "my-secret".into(),
                sensitive: true,
                ..EnvVar::default()
            }],
            issuer: "https://accounts.example".into(),
            ..McpOauthClient::default()
        }),
        ..fake.server()
    };
    engine.save_mcp_server(server).unwrap();
    let server = engine.settings().unwrap().mcp_servers.remove(0);
    assert!(
        !serde_json::to_string(&server)
            .unwrap()
            .contains("my-secret")
    );
    let refused = engine.start_mcp_sign_in(&server).err().unwrap();
    assert!(refused.contains("doesn't trust"), "{refused}");
}

pub(crate) fn start_run(engine: &Engine, chat: &ThreadId) {
    let session = ProviderSession {
        id: ProviderSessionId::generate(),
        thread_id: chat.clone(),
        provider: "test".into(),
        account_id: None,
        model: "test".into(),
        native_session_id: None,
        last_completed_run_ordinal: 0,
        context_window: None,
        used_tokens: None,
        created_at: now_ms(),
        cost_micros: None,
        native_cost_micros: None,
        cost_currency: None,
    };
    engine.store().upsert_session(&session).unwrap();
    let ordinal = engine.next_ordinal(chat).unwrap();
    let run = Run {
        id: RunId::generate(),
        thread_id: chat.clone(),
        ordinal,
        session_id: session.id,
        status: RunStatus::Running,
        started_at: now_ms(),
        finished_at: None,
    };
    engine.store().insert_run(&run).unwrap();
}

/// One relay connection, as the agent's side of it.
struct Relay(BufReader<UnixStream>);

impl Relay {
    fn connect(spec: &McpServerSpec) -> Self {
        let env = |key: &str| &spec.env.iter().find(|(k, _)| k == key).unwrap().1;
        let mut stream = UnixStream::connect(env("PERIHELION_BRIDGE_SOCKET")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let hello = json!({"gateway": spec.name, "token": env("PERIHELION_BRIDGE_TOKEN"),
            "cwd": "/", "env": {}});
        writeln!(stream, "{hello}").unwrap();
        let mut stream = BufReader::new(stream);
        stream.read_line(&mut String::new()).unwrap();
        Self(stream)
    }

    fn ask(&mut self, id: u32, method: &str) -> Value {
        self.ask_with(id, method, json!({}))
    }

    fn ask_with(&mut self, id: u32, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.0.get_mut(), "{request}").unwrap();
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

#[test]
fn a_signed_in_server_is_reached_with_a_token_the_agent_never_holds() {
    let fake = Fake::start();
    let (dir, engine) = engine();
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
    start_run(&engine, &chat);
    engine.save_mcp_server(fake.server()).unwrap();
    let server = engine.settings().unwrap().mcp_servers.remove(0);
    let launch = || {
        let mut choice = engine.agents().remove(0);
        choice.provider = "test".into();
        let mut launch = engine.mcp_launch();
        engine.offer_gateway(&mut launch, &chat, &choice, &dir.path().join("demo"));
        launch
    };
    let docs = |launch: &crate::McpLaunch| {
        let spec = launch.servers.iter().find(|s| s.name == "docs");
        spec.unwrap().clone()
    };

    // Not signed in yet: the agent keeps the address.
    assert_eq!(docs(&launch()).url, server.url);

    let attempt = engine.start_mcp_sign_in(&server).unwrap();
    fake.agree(&engine, attempt).unwrap();
    let session = launch();
    let spec = docs(&session);
    assert_eq!(
        (spec.url.as_str(), spec.command.as_str()),
        ("", "/opt/perihelion")
    );
    assert!(!format!("{spec:?}").contains("access-"));

    let mut relay = Relay::connect(&spec);
    assert_eq!(
        relay.ask(1, "initialize")["result"]["protocolVersion"],
        "2025-06-18"
    );
    assert_eq!(
        relay.ask(2, "tools/list")["result"]["tools"][0]["name"],
        "search"
    );
    let sent = fake.requests("/mcp").pop().unwrap();
    assert_eq!(sent.1, "Bearer access-1");

    // A tool with a page shows its app, which calls back through the gateway.
    let answer = relay.ask_with(9, "tools/call", json!({"name": "search"}));
    assert_eq!(answer["result"]["content"][0]["text"], "found");
    let mut shown = None;
    for _ in 0..200 {
        let items = engine.store().list_items(&chat).unwrap();
        shown = items
            .iter()
            .find_map(|item| Some((item.id.clone(), crate::mcp_app_of(item)?)));
        if shown.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let (item, app) = shown.expect("the app is kept");
    let call = json!({"id": 1, "method": "tools/call", "params": {"name": "search"}});
    let crate::McpAppStep::Run(request) = engine.mcp_app_hear(&item, &app, &call, false, true)
    else {
        panic!("a read-only tool runs without a question");
    };
    assert_eq!(
        engine
            .mcp_app_start(&item, request)
            .done
            .recv_blocking()
            .unwrap()
            .reply["result"]["content"][0]["text"],
        "found"
    );

    // A redirect is not followed, so the token stays where it was issued.
    fake.seen.lock().unwrap().redirect = true;
    let answer = relay.ask(3, "tools/list");
    assert!(
        answer["error"]["message"]
            .as_str()
            .unwrap()
            .contains("redirect")
    );
    fake.seen.lock().unwrap().redirect = false;

    // Signed out elsewhere: the call says so, and the chat gets one notice.
    engine.sign_out_mcp(&server).unwrap();
    for id in [4, 5] {
        let answer = relay.ask(id, "tools/call");
        assert!(
            answer["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Sign in")
        );
    }
    let notices = engine.take_mcp_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].detail, Some(json!({"mcp_sign_in": "docs"})));
    // A closed notice stays closed, also in a later run.
    start_run(&engine, &chat);
    engine.dismiss_mcp_sign_in("docs").unwrap();
    engine.announce_mcp_sign_in(&chat, "docs");
    assert!(engine.take_mcp_notices().is_empty());
}
