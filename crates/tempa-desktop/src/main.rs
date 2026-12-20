use std::path::PathBuf;

use gpui_kit::component::input as edit;
use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::{
    App, AppContext as _, Menu, MenuItem, OsAction, TaskExt as _, WindowBounds, WindowOptions, px,
    size,
};
use tempa_desktop::workspace::{
    self, CloseWindow, MinimizeWindow, NewChat, OpenCommandPalette, OpenSettings, QuitApp,
    ToggleAppearance, ToggleBrowser, ToggleFileExplorer, ToggleSidebar, ToggleTerminal, Workspace,
    ZoomWindow,
};
use tempa_engine::Engine;

#[cfg(any(target_os = "macos", test))]
mod motion_preference;

/// Where Tempa keeps its database and worktrees. `TEMPA_DATA_DIR` overrides it.
fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("TEMPA_DATA_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Tempa")
    } else {
        home.join(".local/share/tempa")
    }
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
            "=== panic at unix {secs} (tempa {}) on thread {}\n{info}\n{}\n",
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

/// `tempa mcp-server`: serves Tempa's own MCP server on stdin/stdout for an
/// agent, reading the same database as the app.
fn serve_mcp(data_dir: &std::path::Path) -> ! {
    let engine = match Engine::open_for_helper(data_dir) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!(
                "tempa mcp-server: can't open {}: {error}",
                data_dir.display()
            );
            std::process::exit(1);
        }
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| data_dir.to_path_buf());
    let stdin = std::io::stdin();
    let result = tempa_engine::serve_mcp(&engine, &cwd, stdin.lock(), std::io::stdout().lock());
    std::process::exit(i32::from(result.is_err()));
}

/// How agents start [`serve_mcp`]: this executable with `mcp-server`, and
/// the data folder in `TEMPA_DATA_DIR`.
fn builtin_mcp_spec(data_dir: &std::path::Path) -> Option<tempa_acp::McpServerSpec> {
    let exe = std::env::current_exe().ok()?;
    Some(tempa_acp::McpServerSpec {
        name: tempa_engine::MCP_SERVER_NAME.to_owned(),
        command: exe.to_string_lossy().into_owned(),
        args: vec![tempa_engine::MCP_SERVER_ARG.to_owned()],
        env: vec![(
            "TEMPA_DATA_DIR".to_owned(),
            data_dir.to_string_lossy().into_owned(),
        )],
    })
}

fn main() {
    let data_dir = data_dir();
    if std::env::args().nth(1).as_deref() == Some(tempa_engine::MCP_SERVER_ARG) {
        serve_mcp(&data_dir);
    }
    install_panic_hook(&data_dir);
    // A Finder launch has no terminal: warnings go to a file instead.
    tempa_engine::file_log::install(&data_dir.join("tempa.log"));
    let engine = match Engine::open(&data_dir) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!(
                "Tempa couldn't open its data folder {}: {error}",
                data_dir.display()
            );
            std::process::exit(1);
        }
    };
    engine.start_local_diagnostics();
    engine.set_builtin_mcp(builtin_mcp_spec(&data_dir));
    let settings = engine.settings().unwrap_or_default();
    // Start the login shell now so the first agent spawn does not wait for it.
    std::thread::spawn(|| {
        tempa_acp::login_path();
    });
    let mode = match std::env::var("TEMPA_THEME").as_deref() {
        Ok("dark") => ThemeMode::Dark,
        Ok("light") => ThemeMode::Light,
        _ if settings.dark_mode => ThemeMode::Dark,
        _ => ThemeMode::Light,
    };

    let app = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    // Closing the window leaves Tempa running, as Mac apps do; clicking the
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
        #[cfg(target_os = "macos")]
        motion_preference::macos::install(cx);
        workspace::init(cx);
        // Elsewhere there is no Dock to reopen from: closing the last window quits.
        #[cfg(not(target_os = "macos"))]
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.set_menus(vec![
            Menu::new("Tempa").items([
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::action("Quit Tempa", QuitApp),
            ]),
            Menu::new("File").items([
                MenuItem::action("New Chat", NewChat),
                MenuItem::separator(),
                MenuItem::action("Close Window", CloseWindow),
            ]),
            Menu::new("Edit").items([
                MenuItem::os_action("Undo", edit::Undo, OsAction::Undo),
                MenuItem::os_action("Redo", edit::Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", edit::Cut, OsAction::Cut),
                MenuItem::os_action("Copy", edit::Copy, OsAction::Copy),
                MenuItem::os_action("Paste", edit::Paste, OsAction::Paste),
                MenuItem::os_action("Select All", edit::SelectAll, OsAction::SelectAll),
            ]),
            Menu::new("View").items([
                MenuItem::action("Toggle Sidebar", ToggleSidebar),
                MenuItem::action("Toggle File Explorer", ToggleFileExplorer),
                MenuItem::action("Toggle Terminal", ToggleTerminal),
                MenuItem::action("Toggle Browser", ToggleBrowser),
                MenuItem::action("Command Palette", OpenCommandPalette),
                MenuItem::action("Toggle Appearance", ToggleAppearance),
            ]),
            Menu::new("Window").items([
                MenuItem::action("Minimize", MinimizeWindow),
                MenuItem::action("Zoom", ZoomWindow),
            ]),
        ]);
        tempa_desktop::theme::apply_preset(
            tempa_desktop::theme::ThemePreset::from_id(&settings.theme_preset),
            mode,
            None,
            cx,
        );
        tempa_desktop::theme::apply_typography(settings.font_size, settings.mono_font_size, cx);
        tempa_desktop::theme::apply_custom_colors(&settings.custom_theme_colors, cx);
        open_main_window(engine, data_dir, cx);
    });
}

/// Opens Tempa's window and brings the app to the front.
fn open_main_window(engine: Engine, data_dir: PathBuf, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(1240.), px(800.)), cx)),
        window_min_size: Some(size(px(820.), px(520.))),
        app_id: Some("dev.tempa.desktop".into()),
        ..TitleBar::window_options()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| Workspace::new(engine, data_dir, window, cx))
    })
    .detach_and_log_err(cx);
    cx.activate(true);
}
