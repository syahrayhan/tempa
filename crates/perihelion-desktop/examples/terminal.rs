//! Opens a window containing only a `TerminalView` that runs a short demo
//! script and then an interactive shell.
//!
//! Set `PERIHELION_THEME=light` for the light theme. Drive it with the scripted
//! driver (debug builds, `--features driver`) to take screenshots.

use gpui_kit::component::*;
use gpui_kit::*;
use perihelion_desktop::terminal_view::TerminalView;

const SCRIPT: &str = "printf '\\033[1;32mperihelion\\033[0m terminal ok\\n'; \
printf 'red: \\033[31mERR\\033[0m  blue: \\033[34mINFO\\033[0m\\n'; \
ls -la /; exec /bin/sh";

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let mode = match std::env::var("PERIHELION_THEME").as_deref() {
                Ok("light") => ThemeMode::Light,
                _ => ThemeMode::Dark,
            };
            perihelion_desktop::theme::apply(mode, None, cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(900.), px(420.)),
                    cx,
                ))),
                ..WindowOptions::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                let view = cx.new(|cx| {
                    TerminalView::with_command(
                        std::env::temp_dir(),
                        "/bin/sh",
                        &["-c", SCRIPT],
                        window,
                        cx,
                    )
                });
                window.focus(&view.focus_handle(cx), cx);
                view
            })
            .detach_and_log_err(cx);
        });
}
