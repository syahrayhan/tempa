mod cli;
mod history_cli;

use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::{App, AppContext as _, TitlebarOptions, WindowOptions, px, size};
use perihelion_desktop::workspace::{self, Workspace};
use perihelion_engine::{AppCall, AppCallError, AppClaim, AppCommand, Engine};

use perihelion_desktop::{motion_preference, window_place};

/// The folders [`default_data_dir`] chooses from: today's, and the one from when the app was
/// called Tempa.
fn default_data_dirs(home: &Path) -> [PathBuf; 2] {
    if cfg!(target_os = "macos") {
        ["Perihelion", "Tempa"].map(|name| home.join("Library/Application Support").join(name))
    } else {
        ["perihelion", "tempa"].map(|name| home.join(".local/share").join(name))
    }
}

/// Default database and worktree location when PERIHELION_DATA_DIR is not set. Data from when the
/// app was called Tempa stays where it is: git and saved paths point into that folder.
fn default_data_dir(home: &Path) -> PathBuf {
    let [now, old] = default_data_dirs(home);
    let has_data = |dir: &Path| {
        // Of a link to a disk that is away nothing is known: opening it fails and says so.
        (dir.is_symlink() && !dir.exists())
            || perihelion_engine::is_there(&perihelion_engine::database_path(dir))
    };
    if !has_data(&now) && has_data(&old) {
        old
    } else {
        now
    }
}

/// Whether the app is still open under its old name.
#[cfg(target_os = "macos")]
fn tempa_is_open() -> bool {
    let id = objc2_foundation::ns_string!("dev.tempa.desktop");
    !objc2_app_kit::NSRunningApplication::runningApplicationsWithBundleIdentifier(id).is_empty()
}

/// Says why Perihelion cannot start, and ends it. A Finder launch has no terminal, and there is no
/// window yet: macOS shows it then.
fn give_up(why: &str) -> ! {
    eprintln!("{why}");
    if cfg!(target_os = "macos") && !std::io::stderr().is_terminal() {
        let alert = "display alert \"Perihelion can\u{2019}t start\" message (item 1 of argv)";
        let _ = std::process::Command::new("/usr/bin/osascript")
            .args(["-e", "on run argv", "-e", alert, "-e", "end run", why])
            .status();
    }
    std::process::exit(1);
}

/// Appends every panic to `crash.log` in the data folder, then runs the default
/// hook. A panic inside an AppKit callback aborts the process, and a Finder
/// launch has no stderr, so this file is the only record of the message.
fn install_panic_hook(data_dir: &std::path::Path) {
    let log_path = data_dir.join("crash.log");
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write as _;
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let thread = std::thread::current();
        let entry = format!(
            "=== panic at unix {secs} (perihelion {}) on thread {}\n{info}\n{}\n",
            env!("CARGO_PKG_VERSION"),
            thread.name().unwrap_or("<unnamed>"),
            std::backtrace::Backtrace::force_capture(),
        );
        let _ = std::fs::create_dir_all(log_path.parent().unwrap_or(&log_path));
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            let _ = file.write_all(entry.as_bytes());
        }
        default_hook(info);
    }));
}

/// `perihelion mcp-server`: serves Perihelion's own MCP server on stdin/stdout for an
/// agent, reading the same database as the app.
fn serve_mcp(data_dir: &std::path::Path) -> ! {
    // Handed to an agent in place of one of the user's servers: it only pipes.
    if let Some(code) = perihelion_engine::run_relay_from_env() {
        std::process::exit(code);
    }
    // Added by hand to an outside client: it gets what the user allowed it, from
    // the running app, and this process opens nothing.
    if std::env::var_os(perihelion_engine::AGENT_MCP_ENV).is_none() {
        let token = std::env::var(perihelion_engine::OUTSIDE_TOKEN_ENV).unwrap_or_default();
        let stdin = std::io::stdin();
        let result = perihelion_engine::serve_outside_mcp(
            data_dir,
            &token,
            stdin.lock(),
            std::io::stdout().lock(),
        );
        std::process::exit(i32::from(result.is_err()));
    }
    let engine = match Engine::open_for_helper(data_dir) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!(
                "perihelion mcp-server: can't open {}: {error}",
                data_dir.display()
            );
            std::process::exit(1);
        }
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| data_dir.to_path_buf());
    let stdin = std::io::stdin();
    let result =
        perihelion_engine::serve_mcp(&engine, &cwd, stdin.lock(), std::io::stdout().lock());
    std::process::exit(i32::from(result.is_err()));
}

/// What a second start hands to the running app.
fn handed_over(args: &[std::ffi::OsString]) -> AppCommand {
    let prefix = format!("{}:", perihelion_engine::LINK_SCHEME);
    args.iter()
        .filter_map(|arg| arg.to_str())
        .find(|arg| arg.starts_with(&prefix))
        .map_or(AppCommand::Activate, |link| AppCommand::Open {
            link: link.to_owned(),
        })
}

/// Gives the running app what this start was asked to do, and ends.
fn hand_over(data_dir: &std::path::Path, command: &AppCommand) -> ! {
    // It may still be starting.
    for _ in 0..50 {
        match perihelion_engine::call_app(data_dir, command) {
            Ok(_) => std::process::exit(0),
            Err(AppCallError::NotRunning) => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(error) => give_up(&error.to_string()),
        }
    }
    give_up("Perihelion is already open and does not answer.")
}

/// How agents start [`serve_mcp`]: this executable with `mcp-server`, and
/// the data folder in `PERIHELION_DATA_DIR`.
fn builtin_mcp_spec(data_dir: &std::path::Path) -> Option<perihelion_acp::McpServerSpec> {
    let exe = std::env::current_exe().ok()?;
    Some(perihelion_acp::McpServerSpec {
        name: perihelion_engine::MCP_SERVER_NAME.to_owned(),
        command: exe.to_string_lossy().into_owned(),
        args: vec![perihelion_engine::MCP_SERVER_ARG.to_owned()],
        env: vec![
            (
                "PERIHELION_DATA_DIR".to_owned(),
                data_dir.to_string_lossy().into_owned(),
            ),
            (perihelion_engine::AGENT_MCP_ENV.to_owned(), "1".to_owned()),
        ],
        ..Default::default()
    })
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // An agent on these pipes: nothing else of the app is opened for it.
    if let [command, agent, rest @ ..] = args.as_slice()
        && command == perihelion_acp::muse::SUBCOMMAND
        && agent == "muse"
    {
        std::process::exit(perihelion_acp::muse::run(rest));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let data_dir = std::env::var_os("PERIHELION_DATA_DIR")
        .or_else(|| std::env::var_os("TEMPA_DATA_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| default_data_dir(&home));
    history_cli::dispatch(&args, &data_dir, &default_data_dirs(&home));
    if args.first().and_then(|arg| arg.to_str()) == Some(perihelion_engine::MCP_SERVER_ARG) {
        serve_mcp(&data_dir);
    }
    // `perihelion app` with no app open starts one, for its folder.
    let folder = cli::dispatch(&args, &data_dir);
    // Before the data folder is opened: opening it takes the turns a running app
    // records for dead.
    let (instance, calls) = match perihelion_engine::claim_app(&data_dir) {
        Ok(AppClaim::First(instance, calls)) => (Some(instance), calls),
        Ok(AppClaim::Running) => hand_over(&data_dir, &handed_over(&args)),
        Err(error) => {
            eprintln!("perihelion: the command line can't reach this window: {error}");
            (None, async_channel::unbounded().1)
        }
    };
    // Both would write the same chats, and this one would take the other's running turns for dead.
    #[cfg(target_os = "macos")]
    if data_dir == default_data_dirs(&home)[1] && tempa_is_open() {
        give_up(
            "Tempa is still open and uses the same chats. Quit Tempa, then open Perihelion again.",
        );
    }
    install_panic_hook(&data_dir);
    // A Finder launch has no terminal: warnings go to a file instead.
    perihelion_engine::file_log::install(&data_dir.join("perihelion.log"));
    // Before the data folder, so that the message names the policy.
    let policy_path = std::path::Path::new(perihelion_engine::POLICY_PATH);
    if let Err(error) = perihelion_engine::ManagedPolicy::load(policy_path, 0) {
        give_up(&error.to_string());
    }
    let engine = match Engine::open(&data_dir) {
        Ok(engine) => engine,
        Err(error) => {
            let why = if data_dir.is_symlink() && !data_dir.exists() {
                "it is a link to a folder that is not there now. Is its disk connected?".to_owned()
            } else {
                error.to_string()
            };
            give_up(&format!(
                "Perihelion couldn't open its data folder {}: {why}",
                data_dir.display()
            ))
        }
    };
    // So that a link to a Forgejo or Gitea server is known before a project of it is opened.
    std::thread::spawn(perihelion_git::refresh_sign_ins);
    // What an earlier run left: sign-in copies first, then the history of
    // agents refused since it was read.
    engine.sweep_sign_in_copies();
    std::thread::spawn({
        let engine = engine.clone();
        move || {
            engine.sweep_mcp_processes();
            if let Err(error) = engine.purge_usage() {
                log::warn!("removing refused agents' usage history failed: {error}");
            }
        }
    });
    engine.start_local_diagnostics();
    engine.start_diagnostics_export();
    engine.use_agent_writers();
    engine.set_builtin_mcp(builtin_mcp_spec(&data_dir));
    let mut settings = engine.settings().unwrap_or_default();
    if let Err(error) = perihelion_desktop::theme::adopt_older_settings(&engine, &mut settings) {
        log::warn!("saving the changes to older settings failed: {error}");
    }
    if let Err(error) = perihelion_desktop::theme::migrate_custom_colors(&engine, &mut settings) {
        log::warn!("moving the custom colours into a theme failed: {error}");
    }
    // Start the login shell now so the first agent spawn does not wait for it.
    std::thread::spawn(|| {
        perihelion_acp::login_path();
    });
    let mode = match std::env::var("PERIHELION_THEME").as_deref() {
        Ok("dark") => ThemeMode::Dark,
        Ok("light") => ThemeMode::Light,
        _ if settings.dark_mode => ThemeMode::Dark,
        _ => ThemeMode::Light,
    };

    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    // What the system asks the app to open comes before there is a window, so it waits in a
    // channel: links, and web pages dropped on the Dock icon or chosen with "Open With".
    let (links, opened) = async_channel::unbounded();
    app.on_open_urls(move |urls| {
        if let Some(page) = workspace::opened_page(&urls) {
            let _ = links.try_send(workspace::Incoming::Page(page));
        }
        for url in urls {
            // Web links come when Perihelion is the default browser, which it can
            // be where it has a browser of its own.
            let web = cfg!(target_os = "macos")
                && (url.starts_with("https:") || url.starts_with("http:"));
            if web || url.starts_with(&format!("{}:", perihelion_engine::LINK_SCHEME)) {
                let _ = links.try_send(workspace::Incoming::Link(url));
            }
        }
    });
    // Closing the window leaves Perihelion running, as Mac apps do; clicking the
    // Dock icon then opens it again.
    app.on_reopen({
        let engine = engine.clone();
        let data_dir = data_dir.clone();
        move |cx| {
            if cx.windows().is_empty() {
                open_main_window(engine.clone(), data_dir.clone(), cx);
            }
        }
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        cx.on_app_quit({
            let engine = engine.clone();
            move |_| {
                engine.stop_usage_reads();
                engine.stop_review_guides();
                engine.stop_secret_reads();
                engine.stop_mcp_servers();
                std::future::ready(())
            }
        })
        .detach();
        motion_preference::install(settings.always_reduce_motion, cx);
        perihelion_desktop::broadcast::install(cx);
        perihelion_desktop::broadcast::apply(settings.broadcast_mode, cx);
        workspace::init_with_settings(&settings, cx);
        workspace::stop_devices_on_quit(engine.clone(), cx);
        perihelion_desktop::voice::install_system(cx);
        perihelion_desktop::snapshot::install_system(
            {
                let (engine, data_dir) = (engine.clone(), data_dir.clone());
                move |what, cx| deliver(what, &engine, &data_dir, cx)
            },
            cx,
        );
        perihelion_desktop::voice::sweep_recordings(engine.clone(), cx);
        workspace::remove_visual_copies(cx);
        perihelion_desktop::updates::watch(&engine, cx);
        // Elsewhere there is no Dock to reopen from: closing the last window quits.
        #[cfg(not(target_os = "macos"))]
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let themes = engine.custom_themes().unwrap_or_default();
        perihelion_desktop::theme::apply_settings(&settings, &themes, mode, None, cx);
        perihelion_desktop::theme::apply_typography(
            settings.font_size,
            settings.mono_font_size,
            cx,
        );
        perihelion_desktop::zoom::install(&engine, cx);
        open_main_window(engine.clone(), data_dir.clone(), cx);
        cx.spawn({
            let (engine, data_dir) = (engine.clone(), data_dir.clone());
            async move |cx| {
                while let Ok(what) = opened.recv().await {
                    cx.update(|cx| deliver(what, &engine, &data_dir, cx));
                }
            }
        })
        .detach();
        if let Some(folder) = folder {
            workspace::receive(workspace::Incoming::Folder(folder), cx);
        }
        cx.spawn(async move |cx| {
            // Held while commands are taken: it is what says this app runs.
            let _instance = instance;
            // Each on its own, so a question to the user holds up no other.
            while let Ok(call) = calls.recv().await {
                let (engine, data_dir) = (engine.clone(), data_dir.clone());
                cx.spawn(async move |cx| answer(call, &engine, &data_dir, cx).await)
                    .detach();
            }
        })
        .detach();
    });
}

/// Hands `what` to the window, which is opened again when it was closed.
fn deliver(what: workspace::Incoming, engine: &Engine, data_dir: &std::path::Path, cx: &mut App) {
    if workspace::receive(what, cx) {
        open_main_window(engine.clone(), data_dir.to_path_buf(), cx);
    }
}

/// Answers one command of the `perihelion` command line or a second start.
async fn answer(
    call: AppCall,
    engine: &Engine,
    data_dir: &std::path::Path,
    cx: &mut gpui_kit::AsyncApp,
) {
    let (background, command) = (engine.clone(), call.command.clone());
    let done = cx
        .background_spawn(async move { background.run_app_command(&command) })
        .await;
    let Some(done) = done else {
        cx.update(|cx| deliver(workspace::Incoming::Call(call), engine, data_dir, cx));
        return;
    };
    // The window runs the turns: a message opens it again.
    let message = match &call.command {
        AppCommand::ThreadStart { .. } | AppCommand::ThreadSend { .. } => true,
        AppCommand::Mcp { tool, .. } => matches!(tool.as_str(), "create_chat" | "send_message"),
        _ => false,
    };
    let changed = message || matches!(call.command, AppCommand::ProjectAdd { .. });
    cx.update(|cx| {
        if changed && (message || !cx.windows().is_empty()) {
            deliver(workspace::Incoming::Changed, engine, data_dir, cx);
        }
    });
    call.answer(done);
}

/// Opens Perihelion's window and brings the app to the front.
fn open_main_window(engine: Engine, data_dir: PathBuf, cx: &mut App) {
    workspace::opening_window(cx);
    let (display_id, window_bounds) = window_place::restore(&engine, cx);
    let (width, height) = window_place::SMALLEST;
    let options = WindowOptions {
        window_bounds: Some(window_bounds),
        display_id,
        window_min_size: Some(size(px(width), px(height))),
        app_id: Some("io.github.syahrayhan.perihelion".into()),
        titlebar: Some(TitlebarOptions {
            traffic_light_position: Some(workspace::traffic_light_position()),
            ..TitleBar::title_bar_options()
        }),
        ..TitleBar::window_options()
    };
    let opening = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| {
            window_place::keep(engine.clone(), window, cx);
            Workspace::at_home(engine, data_dir, window, cx)
        })
    });
    cx.spawn(async move |cx| {
        let opened = opening.await;
        cx.update(|cx| match opened {
            Ok((window, view)) => workspace::take_incoming(window, &view, cx),
            Err(error) => {
                log::error!("couldn't open the window: {error:#}");
                workspace::opening_failed(cx);
            }
        });
    })
    .detach();
    cx.activate(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_from_when_the_app_was_called_tempa_is_used_in_place() {
        let home = tempfile::tempdir().unwrap();
        let [now, old] = default_data_dirs(home.path());
        std::fs::create_dir_all(&old).unwrap();
        // A folder without chats says nothing.
        assert_eq!(default_data_dir(home.path()), now);
        std::fs::write(old.join("tempa.db"), "").unwrap();
        assert_eq!(default_data_dir(home.path()), old);
        std::fs::create_dir_all(&now).unwrap();
        std::fs::write(now.join("perihelion.db"), "").unwrap();
        assert_eq!(default_data_dir(home.path()), now);
    }

    #[test]
    fn a_second_start_hands_over_a_link_or_comes_to_the_front() {
        let link = "perihelion://new?prompt=hi";
        assert_eq!(
            handed_over(&["-x".into(), link.into()]),
            AppCommand::Open {
                link: link.to_owned()
            }
        );
        assert_eq!(handed_over(&["/some/folder".into()]), AppCommand::Activate);
    }

    /// Else a new, empty history would take the place of the one on the disk, for good.
    #[cfg(unix)]
    #[test]
    fn data_on_a_disk_that_is_away_is_not_passed_over() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let [now, old] = default_data_dirs(home.path());
        let disk = home.path().join("disk/Tempa");
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        symlink(&disk, &old).unwrap();
        assert_eq!(default_data_dir(home.path()), old);
        std::fs::create_dir_all(&disk).unwrap();
        assert_eq!(default_data_dir(home.path()), now);
        // The database alone may be a link too.
        symlink(disk.join("gone/tempa.db"), disk.join("tempa.db")).unwrap();
        assert_eq!(default_data_dir(home.path()), old);
    }
}
