use std::path::PathBuf;

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::{
    AppContext as _, Menu, MenuItem, TaskExt as _, WindowBounds, WindowOptions, px, size,
};
use tempa_desktop::workspace::{
    self, NewChat, OpenCommandPalette, OpenSettings, QuitApp, ToggleAppearance, ToggleBrowser,
    ToggleFileExplorer, ToggleSidebar, ToggleTerminal, Workspace,
};
use tempa_engine::Engine;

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

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            workspace::init(cx);
            cx.set_menus(vec![
                Menu::new("Tempa").items([
                    MenuItem::action("Settings…", OpenSettings),
                    MenuItem::separator(),
                    MenuItem::action("Quit Tempa", QuitApp),
                ]),
                Menu::new("File").items([MenuItem::action("New Chat", NewChat)]),
                Menu::new("View").items([
                    MenuItem::action("Toggle Sidebar", ToggleSidebar),
                    MenuItem::action("Toggle File Explorer", ToggleFileExplorer),
                    MenuItem::action("Toggle Terminal", ToggleTerminal),
                    MenuItem::action("Toggle Browser", ToggleBrowser),
                    MenuItem::action("Command Palette", OpenCommandPalette),
                    MenuItem::action("Toggle Appearance", ToggleAppearance),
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
        });
}
