use super::*;
use perihelion_core::ThreadStatus;

#[test]
fn round_trip_uses_only_committed_chat_text_and_detaches_every_identity() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.db");
    let store = Store::open(&source).unwrap();
    store
        .with_conn(|conn| {
            // Keep the connection open throughout export so recent writes are in WAL.
            conn.pragma_update(None, "wal_autocheckpoint", 0)?;
            conn.execute_batch(
                r#"INSERT INTO projects VALUES ('OLD_PROJECT_KEY','First project','/OLD_ROOT_CANARY',1);
                 INSERT INTO projects VALUES ('other','Second project','/ANOTHER_ROOT_CANARY',2);
                 INSERT INTO threads (id, project_id, title, worktree_path, branch, active_session_id, status, created_at, updated_at)
                 VALUES ('OLD_CHAT_KEY','OLD_PROJECT_KEY','Review','/OLD_WORKTREE_CANARY','old','SESSION_CANARY','idle',1,4),
                        ('other-chat','other','Second chat',NULL,NULL,NULL,'idle',1,4);
                 INSERT INTO provider_sessions (id,thread_id,provider,model,native_session_id,created_at,account_id)
                 VALUES ('SESSION_CANARY','OLD_CHAT_KEY','vendor','model','NATIVE_CANARY',0,'ACCOUNT_CANARY');
                 INSERT INTO runs (id,thread_id,ordinal,session_id,status,started_at,finished_at)
                 VALUES ('done','OLD_CHAT_KEY',1,'SESSION_CANARY','completed',0,2),
                        ('live','OLD_CHAT_KEY',2,'SESSION_CANARY','running',3,NULL),
                        ('back','OLD_CHAT_KEY',3,'SESSION_CANARY','rolled_back',4,4);
                 INSERT INTO items (id,thread_id,run_id,kind,text,detail,status,created_at)
                 VALUES ('OLD_ITEM_KEY','OLD_CHAT_KEY','done','user_message','Visible first prompt','{"note":"DETAIL_CANARY"}','completed',1),
                        ('answer','OLD_CHAT_KEY','done','assistant_message','Visible searchable reply',NULL,'completed',1),
                        ('tool','OLD_CHAT_KEY','done','command_execution','TOOL_CANARY',NULL,'completed',1),
                        ('running','OLD_CHAT_KEY','live','user_message','RUNNING_CANARY',NULL,'completed',2),
                        ('rolled-back','OLD_CHAT_KEY','back','assistant_message','ROLLED_BACK_CANARY',NULL,'completed',3),
                        ('unfinished','OLD_CHAT_KEY','done','assistant_message','UNFINISHED_CANARY',NULL,'in_progress',3),
                        ('other-msg','other-chat',NULL,'assistant_message','Second project text',NULL,'completed',5);
                 INSERT INTO kv VALUES ('app_settings','CONFIG_CANARY');
                 INSERT INTO kv VALUES ('provider_accounts','ACCOUNT_CANARY');"#,
            )?;
            Ok(())
        })
        .unwrap();
    let json = temp.path().join("archive.json");
    let counts = HistoryCounts {
        projects: 2,
        chats: 2,
        messages: 3,
    };
    assert_eq!(export(&source, &json).unwrap(), counts);
    let bytes = fs::read(&json).unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    for sensitive in ["CANARY", "OLD_PROJECT_KEY", "OLD_CHAT_KEY", "OLD_ITEM_KEY"] {
        assert!(!text.contains(sensitive));
    }
    assert!(text.contains("Visible first prompt"));
    assert_eq!(inspect(&json).unwrap(), counts);
    // One made when the app was called Tempa.
    let old = json.with_file_name("old.json");
    let text = fs::read_to_string(&json).unwrap();
    fs::write(&old, text.replace(FORMAT, OLD_FORMAT)).unwrap();
    assert_eq!(inspect(&old).unwrap(), counts);
    assert!(export(&source, &json).is_err());
    assert_eq!(fs::read(&json).unwrap(), bytes);

    let target = temp.path().join("fresh");
    assert_eq!(restore(&json, &target).unwrap(), counts);
    assert!(restore(&json, &target).is_err());
    assert_eq!(
        store.get_setting("app_settings").unwrap().as_deref(),
        Some("CONFIG_CANARY")
    );
    assert_eq!(store.list_projects().unwrap().len(), 2);
    let restored = Store::open(target.join("perihelion.db")).unwrap();
    assert!(restored.settings_with_prefix("").unwrap().is_empty());
    assert!(!target.join("accounts").exists());
    assert!(!target.join("worktrees").exists());
    let projects = restored.list_projects().unwrap();
    assert_eq!(projects.len(), 2);
    let p = projects.iter().find(|p| p.name == "First project").unwrap();
    let root = Path::new(&p.root_path);
    assert!(root.starts_with(target.canonicalize().unwrap()));
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    let chats = restored.list_threads(&p.id).unwrap();
    let chat = &chats[0];
    assert_eq!(chat.status, ThreadStatus::Archived);
    assert!(chat.active_session_id.is_none());
    assert!(chat.worktree_path.is_none());
    assert!(restored.list_sessions(&chat.id).unwrap().is_empty());
    assert!(restored.list_runs(&chat.id).unwrap().is_empty());
    let history = restored.list_items(&chat.id).unwrap();
    assert_eq!(
        history.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(),
        ["Visible first prompt", "Visible searchable reply"]
    );
    assert!(
        history
            .iter()
            .all(|i| i.detail.is_none() && i.run_id.is_none() && i.session_id.is_none())
    );
    // A valid clean profile also rebuilds the text-search index.
    assert_eq!(restored.search_items("searchable", 10).unwrap().len(), 1);
}

#[test]
fn invalid_versions_and_unknown_fields_never_create_a_destination() {
    let temp = tempfile::tempdir().unwrap();
    let json = temp.path().join("invalid");
    let dest = temp.path().join("must-remain-absent");
    for document in [
        r#"{"format":"perihelion-chat-history","version":2,"projects":[]}"#,
        r#"{"format":"perihelion-chat-history","version":1,"projects":[],"profile_secret":"x"}"#,
        r#"{"format":"perihelion-chat-history","version":1,"projects":[{"name":"p","chats":[{"title":"t","messages":[{"role":"tool","text":"never","created_at":0}]}]}]}"#,
        r#"{"format":"perihelion-chat-history","version":1,"projects":[{"name":"p","chats":[{"title":"t","messages":[{"role":"user","text":"hello","created_at":9223372036854775807}]}]}]}"#,
    ] {
        fs::write(&json, document).unwrap();
        assert!(inspect(&json).is_err());
        assert!(restore(&json, &dest).is_err());
        assert!(!dest.exists());
    }
}

#[test]
fn oversize_archive_is_rejected_before_create_and_not_silently_clipped() {
    let temp = tempfile::tempdir().unwrap();
    let json = temp.path().join("big");
    File::create(&json)
        .unwrap()
        .set_len((FILE_LIMIT + 1) as u64)
        .unwrap();
    let dest = temp.path().join("must-not-exist");
    assert!(matches!(restore(&json, &dest), Err(HistoryError::TooLarge)));
    assert!(!dest.exists());
}

#[cfg(unix)]
#[test]
fn symlinks_and_existing_folders_are_not_followed_or_replaced() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("archive");
    fs::write(
        &archive,
        r#"{"format":"perihelion-chat-history","version":1,"projects":[]}"#,
    )
    .unwrap();
    let existing = temp.path().join("existing");
    fs::create_dir(&existing).unwrap();
    fs::write(existing.join("canary"), "do not replace").unwrap();
    let symlink = temp.path().join("alias");
    std::os::unix::fs::symlink(&existing, &symlink).unwrap();
    assert!(restore(&archive, &existing).is_err());
    assert!(restore(&archive, &symlink).is_err());
    assert_eq!(
        fs::read_to_string(existing.join("canary")).unwrap(),
        "do not replace"
    );
    let file_link = temp.path().join("archive-link");
    std::os::unix::fs::symlink(&archive, &file_link).unwrap();
    assert!(matches!(inspect(&file_link), Err(HistoryError::NotFile)));
}

#[test]
fn the_chats_of_subagents_are_left_out() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.db");
    let store = Store::open(&source).unwrap();
    store
        .with_conn(|conn| {
            conn.execute_batch(
                "INSERT INTO projects VALUES ('p','Project','/root',1);
                 INSERT INTO threads (id, project_id, title, status, created_at, updated_at)
                 VALUES ('chat','p','Chat','idle',1,1), ('helper','p','Explore','idle',2,2);
                 INSERT INTO subagents (thread_id, agent_session, status, started_at)
                 VALUES ('helper','a','completed',2);
                 INSERT INTO items (id,thread_id,kind,text,status,created_at)
                 VALUES ('one','chat','user_message','Ask','completed',1),
                        ('two','helper','assistant_message','Looking','completed',2);",
            )?;
            Ok(())
        })
        .unwrap();
    let counts = HistoryCounts {
        projects: 1,
        chats: 1,
        messages: 1,
    };
    assert_eq!(
        export(&source, &temp.path().join("new.json")).unwrap(),
        counts
    );
    // A profile the new app has not opened yet has no such table.
    store
        .with_conn(|conn| Ok(conn.execute_batch("DROP TABLE subagents")?))
        .unwrap();
    let older = export(&source, &temp.path().join("old.json")).unwrap();
    assert_eq!(older.chats, 2);
}
