//! End-to-end: the client, the Muse adapter and a `muse serve` written in shell.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use common::{Harness, message_text, stop_reason};
use perihelion_acp::{AgentConnection, AgentLaunch, ClientOptions};

/// Answers each request by its method; a turn says "hello from muse". It
/// leaves a process of its own behind, which has to end with the adapter.
const FAKE_MUSE: &str = r#"#!/bin/sh
here=$(dirname "$0")
echo "$@" >> "$here/args"
sleep 300 >/dev/null 2>&1 &
echo $! > "$here/child.pid"
while IFS= read -r line; do
  case $line in *'"id":'*) ;; *) continue ;; esac
  id=${line#*'"id":'}
  id=${id%%,*}
  result='{}'
  case $line in
    *'"method":"session/start"'*)
      session=${line#*'"sessionId":"'}
      result='{"session":{"sessionId":"'${session%%'"'*}'"}}' ;;
    *'"method":"initialize"'*) result='{"schema":{"version":1}}' ;;
    *'"method":"model/list"'*) result='{"providerId":"meta","models":[]}' ;;
  esac
  case $line in
    *'"method":"turn/start"'*)
      turn=${line#*'"commandId":"'}
      turn=${turn%%'"'*}
      session=${line#*'"sessionId":"'}
      session=${session%%'"'*}
      printf '{"jsonrpc":"2.0","id":%s,"result":{"turnId":"%s"}}\n' "$id" "$turn"
      printf '{"jsonrpc":"2.0","method":"item/completed","params":{"sessionId":"%s","item":{"itemId":"m","revision":1,"kind":"agentMessage","status":"completed","text":"hello from muse"}}}\n' "$session"
      printf '{"jsonrpc":"2.0","method":"turn/completed","params":{"sessionId":"%s","turnId":"%s","terminal":"completed"}}\n' "$session" "$turn"
      ;;
    *) printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result" ;;
  esac
done
"#;

fn launch(muse: &Path) -> AgentLaunch {
    AgentLaunch {
        name: "Muse Code".into(),
        program: env!("CARGO_BIN_EXE_perihelion-mock-agent").into(),
        args: vec![
            "agent-adapter".into(),
            "muse".into(),
            muse.to_string_lossy().into_owned(),
        ],
        ..Default::default()
    }
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn a_prompt_runs_through_muse_and_closing_ends_what_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let muse = dir.path().join("muse");
    std::fs::write(&muse, FAKE_MUSE).unwrap();
    std::fs::set_permissions(&muse, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut h = Harness::start_launch(launch(&muse), ClientOptions::default());
    let session = h.new_session_after_init();
    let events = h.run_prompt(&session, "hi");
    assert_eq!(message_text(&events), "hello from muse");
    assert_eq!(stop_reason(&events), "end_turn");
    let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
    assert_eq!(args.trim(), "serve --trust-workspace");

    let child = std::fs::read_to_string(dir.path().join("child.pid")).unwrap();
    assert!(alive(child.trim()));
    h.conn.shutdown();
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(child.trim()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(child.trim()), "what muse started is still running");
}

#[test]
fn a_missing_muse_says_how_to_get_it() {
    let dir = tempfile::tempdir().unwrap();
    let error = AgentConnection::spawn(
        launch(&dir.path().join("none")),
        dir.path().into(),
        ClientOptions::default(),
    )
    .map(|_| ())
    .unwrap_err()
    .to_string();
    assert!(error.contains("`muse login`"), "{error}");
}
