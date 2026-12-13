use std::path::PathBuf;

use gpui_kit::component::{ThemeMode, TitleBar};
use gpui_kit::{
    AppContext as _, Menu, MenuItem, TaskExt as _, WindowBounds, WindowOptions, px, size,
};
use tempa_desktop::workspace::{
    self, NewChat, OpenCommandPalette, OpenSettings, QuitApp, ToggleAppearance, ToggleFileExplorer,
    ToggleSidebar, ToggleTerminal, Workspace,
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

fn main() {
    let data_dir = data_dir();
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
    let settings = engine.settings().unwrap_or_default();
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
