//! Opens `ReviewView` on a throwaway git repository so the review UI can be seen and driven.
//!
//! The repository lives under the system temp directory. It holds two committed Rust files;
//! one is edited in two places far apart (two hunks) and one new file is left untracked.
//! Set `PERIHELION_THEME=dark` for the dark theme. The repository path is printed to stderr.

use std::path::{Path, PathBuf};
use std::process::Command;

use gpui_kit::component::ThemeMode;
use gpui_kit::*;
use perihelion_desktop::review_view::ReviewView;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .expect("git must be installed to run this example");
    assert!(status.success(), "git {args:?} failed");
}

fn write(dir: &Path, relative: &str, text: &str) {
    let path = dir.join(relative);
    std::fs::create_dir_all(path.parent().expect("file has a parent")).expect("create dir");
    std::fs::write(path, text).expect("write file");
}

/// A Rust file of about sixty lines with one function every few lines.
fn config_source() -> String {
    let mut text = String::from("//! Runtime configuration.\n\n");
    text.push_str("pub const DEFAULT_RETRIES: u32 = 3;\n\n");
    for n in 1..=12 {
        text.push_str(&format!(
            "/// Returns the timeout for step {n}.\npub fn timeout_{n}() -> u64 {{\n    {n} * 100\n}}\n\n"
        ));
    }
    text.push_str("pub fn describe() -> &'static str {\n    \"config\"\n}\n");
    text
}

fn parser_source() -> String {
    "use std::collections::HashMap;\n\n\
     /// Parses `key=value` lines into a map.\n\
     pub fn parse(input: &str) -> HashMap<String, String> {\n    \
         input\n        .lines()\n        .filter_map(|line| line.split_once('='))\n        \
         .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))\n        .collect()\n}\n"
        .to_string()
}

/// Creates the repository and returns its root.
fn create_repository() -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("perihelion-review-example-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create repository dir");
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Perihelion Example"]);
    git(&root, &["config", "user.email", "example@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);

    let config = config_source();
    write(&root, "src/config.rs", &config);
    write(&root, "src/parser.rs", &parser_source());
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "Initial commit"]);

    // Two edits far apart, so the patch for this file has two hunks.
    let edited = config
        .replace(
            "pub const DEFAULT_RETRIES: u32 = 3;",
            "pub const DEFAULT_RETRIES: u32 = 5;\npub const MAX_BACKOFF_MS: u64 = 30_000;",
        )
        .replace("\"config\"", "\"runtime config\"");
    write(&root, "src/config.rs", &edited);

    // An untracked file the agent created.
    write(
        &root,
        "src/retry/backoff.rs",
        "/// Doubles the delay on every attempt, up to a cap.\n\
         pub fn backoff(attempt: u32) -> u64 {\n    \
             (100u64 << attempt.min(8)).min(crate::config::MAX_BACKOFF_MS)\n}\n",
    );
    root
}

fn main() {
    let repository = create_repository();
    eprintln!("review example repository: {}", repository.display());
    let mode = match std::env::var("PERIHELION_THEME").as_deref() {
        Ok("dark") => ThemeMode::Dark,
        _ => ThemeMode::Light,
    };
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            perihelion_desktop::theme::apply(mode, None, cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1100.), px(640.)),
                    cx,
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| ReviewView::new(repository, window, cx))
            })
            .detach_and_log_err(cx);
        });
}
