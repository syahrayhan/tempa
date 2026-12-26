//! Opens the whole `Workspace` on a throwaway data folder with sample projects
//! and chats, so the shell layout can be seen and driven without an agent.
//!
//! Drive it from a script (screenshots, clicks) with the `driver` feature:
//! `GPUI_KIT_DRIVER=stdin cargo run -p perihelion-desktop --features driver --example workspace < script.txt`
//! Set `PERIHELION_THEME=light` for the light theme, and `PERIHELION_PR=ready` for a pull request on the
//! opened chat's branch (see `pr_fixture` for the other states).
//! Set `PERIHELION_PAGE=page.html` for a visual reply with that page in the sample chat.
//! Set `PERIHELION_APP=app.html` for an MCP app with that page there.

mod pr_fixture;

use std::path::{Path, PathBuf};
use std::process::Command;

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::*;
use perihelion_core::{
    Item, ItemId, ItemKind, ItemStatus, ProviderSession, ProviderSessionId, Run, RunId, RunStatus,
    Thread, ThreadId, ThreadStatus, now_ms,
};
use perihelion_desktop::{motion_preference, theme, workspace};
use perihelion_engine::Engine;
use serde_json::json;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(["-c", "user.name=Perihelion Example"])
        .args(["-c", "user.email=example@example.invalid"])
        .args(args)
        .status()
        .expect("git must be installed to run this example");
    assert!(status.success(), "git {args:?} failed");
}

/// A repository with one commit and one uncommitted edit on `branch`.
fn repository(root: &Path, name: &str, branch: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(dir.join("src")).expect("create repository");
    git(&dir, &["init", "-q", "-b", "main"]);
    std::fs::write(
        dir.join("src/queue.ts"),
        "export const queue: string[] = [];\n",
    )
    .expect("write file");
    std::fs::write(dir.join("README.md"), format!("# {name}\n")).expect("write file");
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "Initial commit"]);
    git(&dir, &["checkout", "-q", "-b", branch]);
    std::fs::write(
        dir.join("src/queue.ts"),
        "import { open } from './db';\n\nexport async function enqueue(edit: string) {\n  const db = await open();\n  await db.add('edits', edit);\n}\n",
    )
    .expect("write file");
    dir
}

struct Chat {
    project: usize,
    title: &'static str,
    branch: Option<&'static str>,
    provider: &'static str,
    status: ThreadStatus,
    age: i64,
}

fn seed(engine: &Engine, root: &Path) -> ThreadId {
    let projects = [
        ("harbor-api", "feat/search-rate-limit"),
        ("harbor", "feat/offline-sync"),
        ("fieldnotes", "docs/quickstart"),
        ("dotfiles", "main-work"),
    ]
    .map(|(name, branch)| {
        engine
            .add_project(&repository(root, name, branch))
            .expect("add project")
    });
    let chat = |project, title, branch, provider, status, age| Chat {
        project,
        title,
        branch,
        provider,
        status,
        age,
    };
    use ThreadStatus::{Failed, Idle, NeedsApproval, Running};
    let chats = [
        chat(
            0,
            "Rate limit the public search endpoint",
            Some("feat/search-rate-limit"),
            "codex",
            NeedsApproval,
            MINUTE,
        ),
        chat(
            1,
            "Sync offline edits on reconnect",
            Some("feat/offline-sync"),
            "claude-code",
            Idle,
            24 * MINUTE,
        ),
        chat(
            1,
            "Fix the flaky checkout test",
            Some("fix/flaky-checkout-test"),
            "codex",
            Running,
            41 * MINUTE,
        ),
        chat(
            2,
            "Rewrite the quickstart guide",
            None,
            "opencode",
            Idle,
            HOUR,
        ),
        chat(
            0,
            "Upgrade to Node 24",
            Some("chore/node-24"),
            "claude-code",
            Idle,
            2 * HOUR,
        ),
        chat(
            1,
            "Dark mode for the notes editor",
            Some("feat/editor-dark-mode"),
            "gemini",
            Failed,
            3 * HOUR,
        ),
        chat(3, "Speed up zsh startup", None, "codex", Idle, 5 * HOUR),
        chat(
            0,
            "Cache search results",
            Some("perf/search-cache"),
            "opencode",
            Idle,
            7 * HOUR,
        ),
        chat(
            1,
            "Export notes as CSV",
            Some("feat/csv-export"),
            "claude-code",
            Idle,
            26 * HOUR,
        ),
    ];
    let store = engine.store();
    let now = now_ms();
    let mut opened = None;
    for chat in chats {
        let at = now - chat.age;
        let thread_id = ThreadId::generate();
        let session_id = ProviderSessionId::generate();
        let mut thread = Thread {
            id: thread_id.clone(),
            project_id: projects[chat.project].id.clone(),
            title: chat.title.to_owned(),
            worktree_path: None,
            branch: chat.branch.map(str::to_owned),
            parent_thread_id: None,
            forked_from_item_id: None,
            active_session_id: None,
            status: chat.status,
            created_at: at - 10 * MINUTE,
            updated_at: at,
        };
        store.insert_thread(&thread).expect("insert thread");
        store
            .upsert_session(&ProviderSession {
                id: session_id.clone(),
                thread_id: thread_id.clone(),
                provider: chat.provider.to_owned(),
                account_id: None,
                model: "default".to_owned(),
                native_session_id: None,
                last_completed_run_ordinal: 1,
                context_window: Some(200_000),
                used_tokens: Some(48_000),
                cost_micros: None,
                native_cost_micros: None,
                cost_currency: None,
                created_at: at,
            })
            .expect("insert session");
        thread.active_session_id = Some(session_id.clone());
        store.update_thread(&thread).expect("update thread");
        let run_id = RunId::generate();
        store
            .insert_run(&Run {
                id: run_id.clone(),
                thread_id: thread_id.clone(),
                ordinal: 1,
                session_id: session_id.clone(),
                status: RunStatus::Completed,
                started_at: at - 134_000,
                finished_at: Some(at),
            })
            .expect("insert run");
        let item = |offset: i64, kind, text: &str, detail| Item {
            id: ItemId::generate(),
            thread_id: thread_id.clone(),
            run_id: Some(run_id.clone()),
            run_ordinal: 1,
            session_id: Some(session_id.clone()),
            kind,
            text: text.to_owned(),
            detail,
            status: ItemStatus::Completed,
            run_status: Some(RunStatus::Completed),
            created_at: at - 134_000 + offset,
        };
        let items = if chat.title.starts_with("Sync offline") {
            opened = Some(thread_id.clone());
            vec![
                item(
                    0,
                    ItemKind::UserMessage,
                    "Notes typed offline are lost on reload. Queue edits locally and sync them when we reconnect.",
                    None,
                ),
                item(
                    1_000,
                    ItemKind::Reasoning,
                    "Look at how edits are written today, then queue them in IndexedDB.",
                    None,
                ),
                item(
                    2_000,
                    ItemKind::ToolCall,
                    "Read src/queue.ts",
                    Some(json!({"kind": "read"})),
                ),
                item(
                    3_000,
                    ItemKind::CommandExecution,
                    "pnpm test queue\n\n14 passed",
                    Some(json!({"exit_code": 0})),
                ),
                item(
                    4_000,
                    ItemKind::FileChange,
                    "src/queue.ts",
                    Some(json!({"path": "src/queue.ts"})),
                ),
                item(
                    134_000,
                    ItemKind::AssistantMessage,
                    "Offline edits now survive a reload and sync when the connection returns.\n\n- **Queue first.** Every edit is written to IndexedDB before it is sent, in `queue.ts`.\n- **Replay in order.** On reconnect the queue drains oldest first and stops at the first failure.\n- **Conflicts.** Last write wins per note. The server timestamp breaks ties.\n\n| Check | Result |\n| --- | --- |\n| Unit tests | 14 passed |\n| Typecheck | Clean |\n| Bundle size | +1.2 kB |\n\nI tested it by hand too: typed with the network off, reloaded, went back online, and the note saved. Want me to open a pull request?",
                    None,
                ),
            ]
        } else {
            // One reply shows code in its colours.
            let reply = if chat.title == "Cache search results" {
                "Results are kept for a minute:\n\n```ts\n// One entry per query and page.\nconst TTL_MS = 60_000;\n\nexport async function search(query: string, page = 1): Promise<Result[]> {\n  const key = `${query.trim()}:${page}`;\n  const hit = cache.get(key);\n  if (hit && Date.now() - hit.at < TTL_MS) return hit.results;\n  const results = await db.search(query, { page, limit: 20 });\n  cache.set(key, { at: Date.now(), results });\n  return results;\n}\n```\n\nTry it:\n\n```sh\ncurl -s \"localhost:3000/search?q=boats\" | jq '.results | length'\n```"
            } else {
                "Done."
            };
            vec![
                item(0, ItemKind::UserMessage, chat.title, None),
                item(134_000, ItemKind::AssistantMessage, reply, None),
            ]
        };
        for item in &items {
            store.insert_item(item).expect("insert item");
        }
        if chat.title.starts_with("Sync offline")
            && let Ok(page) = std::env::var("PERIHELION_PAGE")
        {
            let page = std::fs::read_to_string(page).expect("read PERIHELION_PAGE");
            // A page is published by a turn that is running.
            let finish = |status| store.finish_run(&run_id, status, at).expect("set the run");
            finish(RunStatus::Running);
            let detail = json!({"html_render": {"title": "Page", "height": 240}});
            store
                .insert_html_render(&thread_id, "Visual: Page", detail, &page)
                .expect("publish the page")
                .expect("a running turn");
            finish(RunStatus::Completed);
        }
        if chat.title.starts_with("Sync offline")
            && let Ok(page) = std::env::var("PERIHELION_APP")
        {
            let page = std::fs::read_to_string(page).expect("read PERIHELION_APP");
            let finish = |status| store.finish_run(&run_id, status, at).expect("set the run");
            finish(RunStatus::Running);
            let detail = json!({"mcp_app": {"server": "charts", "tool": "sales", "input": {},
                "result": {"content": [{"type": "text", "text": "March: 42 orders"}]}}});
            store
                .insert_app_page(&thread_id, "App from charts: sales", detail, &page)
                .expect("keep the app")
                .expect("a running turn");
            finish(RunStatus::Completed);
        }
    }
    opened.expect("the sample chat exists")
}

fn main() {
    let root = std::env::temp_dir().join(format!(
        "perihelion-workspace-example-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    std::fs::create_dir_all(&data_dir).expect("create data folder");
    // Before the engine, which starts threads.
    let pr = pr_fixture::state();
    if let Some(state) = &pr {
        pr_fixture::install(&root, state);
    }
    let engine = Engine::open(&data_dir).expect("open the data folder");
    seed(&engine, &root);
    if pr.is_some() {
        git(
            &root.join("harbor"),
            &[
                "remote",
                "add",
                "origin",
                "https://github.example.invalid/harbor/app.git",
            ],
        );
    }
    if let Some(state) = &pr {
        pr_fixture::seed(&engine, state);
    }
    let mut settings = engine.settings().unwrap_or_default();
    settings.onboarding_completed = true;
    let mode = match std::env::var("PERIHELION_THEME").as_deref() {
        Ok("light") => ThemeMode::Light,
        _ => ThemeMode::Dark,
    };
    // A screenshot's mode must not follow the machine's.
    settings.follow_system_appearance = false;
    settings.dark_mode = mode == ThemeMode::Dark;
    engine.save_settings(&settings).expect("save settings");
    eprintln!("data folder: {}", data_dir.display());
    let themes = engine.custom_themes().unwrap_or_default();

    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    app.run(move |cx| {
        gpui_kit::init(cx);
        motion_preference::install(true, cx);
        workspace::init_with_settings(&settings, cx);
        theme::apply_settings(&settings, &themes, mode, None, cx);
        theme::apply_typography(settings.font_size, settings.mono_font_size, cx);
        perihelion_desktop::zoom::install(&engine, cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(1440.), px(900.)), cx)),
            titlebar: Some(TitlebarOptions {
                traffic_light_position: Some(workspace::traffic_light_position()),
                ..TitleBar::title_bar_options()
            }),
            ..TitleBar::window_options()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| workspace::Workspace::new(engine, data_dir, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
