use super::*;
use crate::{AgentChoice, Isolation, ProviderAccount};
use perihelion_acp::{AgentEvent, AgentLaunch, ToolKind, ToolStatus};

fn control(engine: &Engine, request: DiagnosticControl) -> DiagnosticReply {
    // An unresponsive disk worker must fail the fixture, not stall CI.
    let reply = engine.diagnostic_control(request);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match reply.try_recv() {
            Ok(value) => return value,
            Err(async_channel::TryRecvError::Closed) => panic!("worker closed before reporting"),
            Err(async_channel::TryRecvError::Empty) => {
                assert!(Instant::now() < deadline, "diagnostic worker timed out");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

#[test]
fn recorder_persists_fixed_buckets_only_and_clear_does_not_touch_other_logs() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("DATA_PATH_CANARY");
    let engine = Engine::open(&data).unwrap();
    assert!(
        !control(&engine, DiagnosticControl::Preview)
            .unwrap()
            .enabled()
    );
    assert!(engine.diagnostic_start().is_none());
    assert!(!data.join(storage::FOLDER).exists());
    assert!(
        control(&engine, DiagnosticControl::SetEnabled(true))
            .unwrap()
            .enabled()
    );
    assert!(
        !data.join(storage::FOLDER).exists(),
        "opening preview did not create a log"
    );

    let project_path = temp.path().join("SOURCE_PATH_CANARY");
    std::fs::create_dir(&project_path).unwrap();
    let project = engine.add_project(&project_path).unwrap();
    let thread = engine
        .create_thread(&project.id, "TITLE_CANARY", Isolation::ProjectRoot)
        .unwrap();
    let account = ProviderAccount {
        id: "account-id-canary".into(),
        provider_id: "opencode".into(),
        label: "ACCOUNT_LABEL_CANARY".into(),
    };
    // Test identity, not a real provider path or credential read.
    engine
        .store()
        .set_setting(
            "provider_accounts",
            &serde_json::json!({"accounts":[&account]}).to_string(),
        )
        .unwrap();
    perihelion_acp::prepare_profile(
        &account.provider_id,
        &engine.provider_account_dir(&account).unwrap(),
        perihelion_acp::AuthMode::OfficialCli,
    )
    .unwrap();
    let choice = AgentChoice {
        id: "AGENT_ID_CANARY".into(),
        label: "AGENT_LABEL_CANARY".into(),
        provider: account.provider_id.clone(),
        model: "MODEL_CANARY".into(),
        account: Some(account),
        launch: AgentLaunch {
            name: "LAUNCH_CANARY".into(),
            program: "NEVER_LAUNCHED_CANARY".into(),
            args: vec!["ARGV_CANARY".into()],
            env: vec![("TOKEN_CANARY".into(), "SECRET_CANARY".into())],
            env_remove: vec![],
        },
        available: false,
        offline: true,
        models: vec![],
        options: vec![],
        needs_account: false,
        enabled: true,
    };
    let refused = engine
        .connect(
            &AgentChoice {
                needs_account: true,
                enabled: true,
                ..choice.clone()
            },
            &project_path,
        )
        .unwrap_err();
    assert!(refused.to_string().contains("AGENT_LABEL_CANARY"));
    let plan = engine
        .begin_turn(&thread.id, &choice, "PROMPT_CANARY", false)
        .unwrap();
    assert!(plan.prompt_text.contains("PROMPT_CANARY"));
    let mut recorder = engine.recorder(&plan);
    recorder.prompt_dispatched("diagnostics-test");
    recorder.apply(&AgentEvent::SessionStarted {
        session_id: "NATIVE_ID_CANARY".into(),
    });
    recorder.apply(&AgentEvent::Stderr {
        line: "STDERR_CANARY https://PRIVATE_URL_CANARY".into(),
    });
    for text in ["", "ANSWER_CANARY", "SECOND_CHUNK_CANARY"] {
        recorder.apply(&AgentEvent::MessageChunk {
            session_id: "NATIVE_ID_CANARY".into(),
            text: text.into(),
        });
    }
    recorder.apply(&AgentEvent::ToolCall {
        session_id: "NATIVE_ID_CANARY".into(), tool_call_id: "TOOL_ID_CANARY".into(), title: "OUTPUT_CANARY".into(), kind: ToolKind::Execute, status: ToolStatus::InProgress,
        raw_input: serde_json::json!({"command":"COMMAND_CANARY", "credential":"CREDENTIAL_CANARY"}), locations: vec!["/PRIVATE_FILE_CANARY".into()],
    });
    recorder.apply(&AgentEvent::PermissionRequest {
        session_id: "NATIVE_ID_CANARY".into(),
        request_id: "APPROVAL_ID_CANARY".into(),
        tool_call_id: "TOOL_ID_CANARY".into(),
        title: "APPROVAL_TEXT_CANARY".into(),
        options: vec![],
    });
    recorder.apply(&AgentEvent::Usage {
        session_id: "NATIVE_ID_CANARY".into(),
        used_tokens: 1_736_528,
        context_window: 9_876_543,
        cost: None,
    });
    recorder.apply(&AgentEvent::Error {
        message: "PROVIDER_ERROR_CANARY".into(),
    });
    recorder.apply(&AgentEvent::PromptFinished {
        session_id: "NATIVE_ID_CANARY".into(),
        stop_reason: "cancelled".into(),
    });
    recorder.apply(&AgentEvent::Exited { code: Some(123) });
    let preview = control(&engine, DiagnosticControl::Preview).unwrap();
    assert!(preview.has_samples());
    let text = preview.redacted_text();
    assert!(text.contains("Agent startup & handshake: 1 recorded, 1 failed"));
    assert!(text.contains("First assistant response: 1 recorded"));
    assert!(text.contains("Approval wait: 1 recorded"));
    assert!(text.contains("Assistant turn: 1 recorded, 0 failed, 1 cancelled"));
    assert!(!text.to_ascii_lowercase().contains("canary"));
    assert!(!text.contains("1736528"));
    let folder = data.join(storage::FOLDER);
    let mut slots = std::fs::read_dir(&folder).unwrap();
    let log = std::fs::read_to_string(slots.next().unwrap().unwrap().path()).unwrap();
    assert!(slots.next().is_none());
    assert_eq!(log.lines().count(), 4);
    assert!(!log.to_ascii_lowercase().contains("canary"));
    assert!(!log.contains("1736528"));
    for line in log.lines() {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        let record = value.as_object().unwrap();
        let mut keys: Vec<_> = record.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "duration_bucket",
                "operation",
                "outcome",
                "schema",
                "utc_day",
                "utc_minute"
            ]
        );
    }
    assert!(
        !control(&engine, DiagnosticControl::SetEnabled(false))
            .unwrap()
            .enabled()
    );
    assert!(
        control(&engine, DiagnosticControl::Preview)
            .unwrap()
            .has_samples(),
        "off does not delete"
    );
    assert!(engine.diagnostic_start().is_none());
    let reopened = Engine::open(&data).unwrap();
    assert!(
        !control(&reopened, DiagnosticControl::Preview)
            .unwrap()
            .enabled()
    );
    let other = folder.join("unknown-file");
    let legacy = data.join("crash.log");
    std::fs::write(&other, "keep me").unwrap();
    std::fs::write(&legacy, "LEGACY_CRASH_CANARY").unwrap();
    assert!(
        !control(&engine, DiagnosticControl::Clear)
            .unwrap()
            .has_samples()
    );
    assert_eq!(std::fs::read_to_string(other).unwrap(), "keep me");
    assert_eq!(
        std::fs::read_to_string(legacy).unwrap(),
        "LEGACY_CRASH_CANARY"
    );
}

#[test]
fn busy_writer_drops_samples_without_waiting_and_clear_rejects_in_flight_timings() {
    let state = Arc::new(State::default());
    state.enabled.store(true, Ordering::Release);
    let (tx, rx) = mpsc::sync_channel(1);
    let diag = Diagnostics {
        state: state.clone(),
        tx,
        unsent: Default::default(),
    };
    let watch = diag.stopwatch().unwrap();
    let (done, completed) = mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..5000 {
            diag.record(watch, Operation::AgentTurn, Outcome::Success);
        }
        let _ = done.send(());
    });
    completed
        .recv_timeout(Duration::from_secs(2))
        .expect("producer never waits on a saturated queue");
    assert!(matches!(rx.recv().unwrap(), Command::Record(_, _)));
    assert_eq!(state.dropped.load(Ordering::Relaxed), 4999);

    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(temp.path()).unwrap();
    control(&engine, DiagnosticControl::SetEnabled(true)).unwrap();
    let before = engine.diagnostic_start();
    control(&engine, DiagnosticControl::Clear).unwrap();
    engine.diagnostic_finish(before, Operation::AgentTurn, Outcome::Success);
    assert!(
        !control(&engine, DiagnosticControl::Preview)
            .unwrap()
            .has_samples()
    );
    engine.diagnostic_finish(
        engine.diagnostic_start(),
        Operation::AgentTurn,
        Outcome::Success,
    );
    assert!(
        control(&engine, DiagnosticControl::Preview)
            .unwrap()
            .has_samples()
    );
}

#[test]
fn unreachable_diagnostic_folder_keeps_engine_working_and_reports_only_generic_failure() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(temp.path()).unwrap();
    std::fs::write(
        temp.path().join(storage::FOLDER),
        "unrelated contents; FILE_CANARY",
    )
    .unwrap();
    control(&engine, DiagnosticControl::SetEnabled(true)).unwrap();
    engine.diagnostic_finish(
        engine.diagnostic_start(),
        Operation::AgentConnect,
        Outcome::Failed,
    );
    let report = control(&engine, DiagnosticControl::Preview).unwrap();
    assert!(report.storage_failed());
    assert!(!report.has_samples());
    assert!(!report.redacted_text().contains("CANARY"));
    assert_eq!(
        control(&engine, DiagnosticControl::Clear).unwrap_err(),
        DiagnosticError::CouldNotClear
    );
    assert!(engine.settings().is_ok());
    assert_eq!(
        std::fs::read_to_string(temp.path().join(storage::FOLDER)).unwrap(),
        "unrelated contents; FILE_CANARY"
    );
}

#[test]
fn slots_enforce_capacity_and_remove_expired_files() {
    let temp = tempfile::tempdir().unwrap();
    let today = utc_day();
    let mut slots = storage::Slots::new(temp.path().to_path_buf());
    let event = Event {
        schema: SCHEMA,
        utc_day: today,
        utc_minute: None,
        operation: Operation::FirstResponse,
        outcome: Outcome::Success,
        duration_bucket: DurationBucket::Under500Ms,
    };
    assert!(slots.append(event).unwrap());
    let path = std::fs::read_dir(temp.path().join(storage::FOLDER))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(storage::MAX_SLOT_BYTES).unwrap();
    assert!(!slots.append(event).unwrap());
    assert_eq!(file.metadata().unwrap().len(), storage::MAX_SLOT_BYTES);
    file.set_modified(UNIX_EPOCH + Duration::from_secs(u64::from(today - RETENTION_DAYS) * 86400))
        .unwrap();
    slots.purge_expired(today).unwrap();
    assert!(!path.exists());
}

#[cfg(unix)]
#[test]
fn slots_reject_links_and_never_read_modify_or_clear_their_targets() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let sentinel = temp.path().join("outside");
    std::fs::write(&sentinel, "LINK_TARGET_CANARY").unwrap();
    let mut slots = storage::Slots::new(data.clone());
    let event = Event {
        schema: SCHEMA,
        utc_day: utc_day(),
        utc_minute: None,
        operation: Operation::FirstResponse,
        outcome: Outcome::Success,
        duration_bucket: DurationBucket::Under100Ms,
    };
    let folder = data.join(storage::FOLDER);
    symlink(temp.path(), &folder).unwrap();
    assert!(slots.append(event).is_err());
    assert!(slots.clear().is_err());
    std::fs::remove_file(&folder).unwrap();
    std::fs::create_dir(&folder).unwrap();
    let leaf = folder.join(format!("slot-{}.ndjson", event.utc_day % RETENTION_DAYS));
    for soft in [true, false] {
        if soft {
            symlink(&sentinel, &leaf).unwrap();
        } else {
            std::fs::hard_link(&sentinel, &leaf).unwrap();
        }
        assert!(slots.append(event).is_err());
        assert!(
            slots
                .read_events(event.utc_day, |_| panic!("read link target"))
                .is_err()
        );
        assert!(slots.clear().is_err());
        assert_eq!(
            std::fs::read_to_string(&sentinel).unwrap(),
            "LINK_TARGET_CANARY"
        );
        std::fs::remove_file(&leaf).unwrap();
    }
}

#[test]
fn the_trace_summary_lists_the_busiest_spans_first_and_writes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().canonicalize().unwrap();
    assert!(
        trace_summary(&data, 25, None)
            .unwrap()
            .starts_with("No spans found in ")
    );
    assert!(!data.join(storage::FOLDER).exists());

    let mut slots = storage::Slots::new(data.clone());
    let mut record = |operation, outcome, millis| {
        let event = Event {
            schema: SCHEMA,
            utc_day: utc_day(),
            utc_minute: None,
            operation,
            outcome,
            duration_bucket: DurationBucket::bucket(Duration::from_millis(millis)),
        };
        assert!(slots.append(event).unwrap());
    };
    record(Operation::AgentConnect, Outcome::Success, 50);
    record(Operation::AgentTurn, Outcome::Success, 1000);
    record(Operation::AgentTurn, Outcome::Failed, 3000);
    record(Operation::AgentTurn, Outcome::Cancelled, 70_000);
    let all = trace_summary(&data, 25, None).unwrap();
    let lines: Vec<&str> = all.lines().collect();
    assert_eq!(lines[0], "4 spans recorded in the last 7 days.");
    let cells = |line: &str| -> Vec<String> {
        line.split("  ")
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .map(str::to_string)
            .collect()
    };
    assert_eq!(
        cells(lines[3]),
        [
            "Assistant turn",
            "3",
            "2–<10 s",
            "60 s or more",
            "60 s or more",
            "1",
            "1"
        ]
    );
    assert_eq!(cells(lines[4])[0], "Agent startup & handshake");
    let one = trace_summary(&data, 1, None).unwrap();
    assert!(!one.contains("handshake"));
    assert!(one.ends_with("1 more span name. Use --limit to show more."));

    let today = utc_day() % RETENTION_DAYS;
    let other = format!("slot-{}.ndjson", (today + 1) % RETENTION_DAYS);
    std::fs::create_dir(data.join(storage::FOLDER).join(other)).unwrap();
    let rest = trace_summary(&data, 25, None).unwrap();
    assert!(rest.starts_with(&all), "a damaged file hides no other");
    assert!(rest.contains("Not every file could be read"));
}

#[test]
fn a_trace_summary_since_a_while_ago_leaves_older_and_undated_samples_out() {
    let folder = tempfile::tempdir().unwrap();
    let data = folder.path().to_path_buf();
    let mut slots = storage::Slots::new(data.clone());
    for minute in [Some(utc_minute()), Some(utc_minute() - 120), None] {
        let event = Event {
            schema: SCHEMA,
            utc_day: utc_day(),
            utc_minute: minute,
            operation: Operation::AgentTurn,
            outcome: Outcome::Success,
            duration_bucket: DurationBucket::Under100Ms,
        };
        assert!(slots.append(event).unwrap());
    }
    let all = trace_summary(&data, 25, None).unwrap();
    assert!(
        all.starts_with("3 spans recorded in the last 7 days."),
        "{all}"
    );
    let lately = trace_summary(&data, 25, Some((30, "30m"))).unwrap();
    assert!(
        lately.starts_with("1 span recorded in the last 30m."),
        "{lately}"
    );
}
