//! The `perihelion` command in a terminal, as T3 Code's `t3 app`, `t3 project`,
//! `t3 thread` and `t3 doctor`. It asks the running app over its socket. `trace summary`,
//! as `t3 trace summary`, only reads the diagnostics files.

use std::ffi::OsString;
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use perihelion_engine::diagnostics::trace_summary;
use perihelion_engine::{AppCallError, AppClaim, AppCommand, Engine, call_app, claim_app};
use serde_json::{Value, json};

const USAGE: &str = "Usage:
  perihelion                              Open Perihelion
  perihelion app [FOLDER]                 Open a folder as a project in the app
  perihelion project add FOLDER           Add a project
  perihelion thread start FOLDER MESSAGE  Start a chat in a project (prints its id)
      [--title TITLE] [--provider ID] [--model ID] [--worktree] [--wait] [--json]
  perihelion thread send ID MESSAGE [--wait] [--json]
  perihelion thread show ID [--json]
  perihelion thread list [--json]
  perihelion thread settle ID
  perihelion doctor [--fix]               Check the database; --fix reclaims space
  perihelion trace summary [--limit N]    Summarize local diagnostics: counts and latency
  perihelion mcp-server                   Serve MCP to an outside agent
  perihelion --version                    Print the version

MESSAGE - reads the message from standard input. With --wait the reply is printed:
exit code 1 means the turn failed or was not run, 2 that it waits for you in the app.";

/// How often `--wait` asks.
const WAIT_POLL: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq)]
enum Parsed {
    Help,
    Version,
    Doctor {
        fix: bool,
    },
    Trace {
        limit: usize,
    },
    Send {
        command: AppCommand,
        wait: bool,
        json: bool,
    },
}

/// The words after `perihelion`. `None`: they are not a command.
fn parse(
    args: &[String],
    cwd: &Path,
    stdin: &dyn Fn() -> Result<String, String>,
) -> Option<Result<Parsed, String>> {
    let (first, rest) = args.split_first()?;
    let command = first.as_str();
    if !matches!(
        command,
        "app"
            | "project"
            | "thread"
            | "doctor"
            | "trace"
            | "help"
            | "--help"
            | "-h"
            | "--version"
            | "-V"
    ) {
        return None;
    }
    Some(parse_command(command, rest, cwd, stdin))
}

fn parse_command(
    command: &str,
    rest: &[String],
    cwd: &Path,
    stdin: &dyn Fn() -> Result<String, String>,
) -> Result<Parsed, String> {
    let mut words = Vec::new();
    let mut limit = 25;
    let (mut wait, mut json, mut fix, mut worktree) = (false, false, false, false);
    let (mut title, mut provider, mut model) = (None, None, None);
    let mut rest = rest.iter();
    while let Some(word) = rest.next() {
        let mut value = || {
            rest.next()
                .cloned()
                .ok_or_else(|| format!("{word} needs a value."))
        };
        match word.as_str() {
            "--wait" => wait = true,
            "--json" => json = true,
            "--fix" => fix = true,
            "--worktree" => worktree = true,
            "--title" => title = Some(value()?),
            "--limit" => {
                limit = (value()?.parse().ok())
                    .filter(|limit| *limit > 0)
                    .ok_or("--limit needs a number above 0.")?;
            }
            "--since" => {
                return Err(
                    "--since isn't available: local diagnostics keep the day of a span, \
                     not its time."
                        .into(),
                );
            }
            "--provider" => provider = Some(value()?),
            "--model" => model = Some(value()?),
            "--help" | "-h" => return Ok(Parsed::Help),
            flag if flag.starts_with("--") => return Err(format!("Unknown option {flag}.")),
            _ => words.push(word.as_str()),
        }
    }
    let folder = |path: &str| -> Result<PathBuf, String> {
        let path = cwd.join(path);
        path.canonicalize()
            .ok()
            .filter(|path| path.is_dir())
            .ok_or_else(|| format!("There is no folder at {}.", path.display()))
    };
    let message = |word: &str| {
        if word == "-" {
            stdin()
        } else {
            Ok(word.to_owned())
        }
    };
    let id = |word: &str| word.to_owned();
    let command = match (command, words.as_slice()) {
        ("help" | "--help" | "-h", _) => return Ok(Parsed::Help),
        ("--version" | "-V", _) => return Ok(Parsed::Version),
        ("doctor", []) => return Ok(Parsed::Doctor { fix }),
        ("trace", ["summary"]) => return Ok(Parsed::Trace { limit }),
        ("app", []) => AppCommand::App { path: folder(".")? },
        ("app", [path]) => AppCommand::App {
            path: folder(path)?,
        },
        ("project", ["add", path]) => AppCommand::ProjectAdd {
            path: folder(path)?,
        },
        ("thread", ["start", path, prompt]) => AppCommand::ThreadStart {
            path: folder(path)?,
            prompt: message(prompt)?,
            title,
            provider,
            model,
            worktree,
        },
        ("thread", ["send", chat, prompt]) => AppCommand::ThreadSend {
            id: id(chat),
            prompt: message(prompt)?,
        },
        ("thread", ["show", chat]) => AppCommand::ThreadShow { id: id(chat) },
        ("thread", ["list"]) => AppCommand::ThreadList,
        ("thread", ["settle", chat]) => AppCommand::ThreadSettle { id: id(chat) },
        _ => return Err("That command is not complete. See perihelion --help.".into()),
    };
    Ok(Parsed::Send {
        command,
        wait,
        json,
    })
}

/// Text of a chat on a terminal, without the codes that would drive it.
fn plain(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect()
}

fn read_stdin() -> Result<String, String> {
    if std::io::stdin().is_terminal() {
        eprintln!("Type the message, then Control-D.");
    }
    let mut text = String::new();
    std::io::stdin()
        .take(1024 * 1024)
        .read_to_string(&mut text)
        .map_err(|error| format!("Couldn't read the message: {error}"))?;
    Ok(text)
}

/// Runs the command in `args` and ends the process; returns when they are not a
/// command. The folder returned is what `perihelion app` asked for while no app
/// ran: this process becomes the app and opens it.
pub(crate) fn dispatch(args: &[OsString], data_dir: &Path) -> Option<PathBuf> {
    let args: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let parsed = parse(&args, &cwd, &read_stdin)?;
    let mut folder = None;
    let code = match parsed.and_then(|parsed| match parsed {
        Parsed::Help => {
            println!("{USAGE}");
            Ok(Some(0))
        }
        Parsed::Version => {
            println!("perihelion {}", env!("CARGO_PKG_VERSION"));
            Ok(Some(0))
        }
        Parsed::Doctor { fix } => doctor(data_dir, fix).map(Some),
        Parsed::Trace { limit } => trace_summary(data_dir, limit)
            .map(|text| {
                // A pager that closed early is no fault.
                let _ = writeln!(std::io::stdout(), "{text}");
                Some(0)
            })
            .map_err(|error| format!("Can't read the local diagnostics: {error}.")),
        Parsed::Send {
            command,
            wait,
            json,
        } => {
            if let AppCommand::App { path } = &command {
                folder = Some(path.clone());
            }
            send(data_dir, command, wait, json)
        }
    }) {
        Ok(Some(code)) => code,
        Ok(None) => return folder,
        Err(error) => {
            eprintln!("perihelion: {}", plain(&error));
            1
        }
    };
    std::process::exit(code);
}

/// Sends `command` and prints the answer. `Ok(None)`: no app runs and this
/// process should become it.
fn send(
    data_dir: &Path,
    command: AppCommand,
    wait: bool,
    as_json: bool,
) -> Result<Option<i32>, String> {
    let answer = match call_app(data_dir, &command) {
        Ok(answer) => answer,
        Err(AppCallError::NotRunning) if matches!(command, AppCommand::App { .. }) => {
            return Ok(None);
        }
        Err(error) => return Err(error.to_string()),
    };
    let sent = matches!(
        command,
        AppCommand::ThreadStart { .. } | AppCommand::ThreadSend { .. }
    );
    if sent && wait {
        return await_reply(data_dir, &answer, as_json).map(Some);
    }
    if as_json {
        println!("{answer:#}");
    } else {
        print_plain(&command, &answer);
    }
    Ok(Some(0))
}

fn print_plain(command: &AppCommand, answer: &Value) {
    let text = |value: &Value, key: &str| plain(value[key].as_str().unwrap_or(""));
    match command {
        AppCommand::ThreadStart { .. } | AppCommand::ProjectAdd { .. } => {
            println!("{}", text(answer, "id"));
        }
        AppCommand::ThreadList => {
            for chat in answer.as_array().into_iter().flatten() {
                println!(
                    "{}  {:<11}  {}  {}",
                    text(chat, "id"),
                    text(chat, "status"),
                    text(chat, "project"),
                    text(chat, "title").replace('\n', " "),
                );
            }
        }
        AppCommand::ThreadShow { .. } => {
            println!("# {} [{}]", text(answer, "title"), text(answer, "status"));
            for message in answer["messages"].as_array().into_iter().flatten() {
                println!("\n{}:\n{}", text(message, "role"), text(message, "text"));
            }
        }
        _ => {}
    }
}

/// Waits for the turn of the message just sent.
fn await_reply(data_dir: &Path, sent: &Value, as_json: bool) -> Result<i32, String> {
    let id = sent["id"].as_str().unwrap_or("").to_owned();
    loop {
        std::thread::sleep(WAIT_POLL);
        let status = call_app(data_dir, &AppCommand::ThreadStatus { id: id.clone() })
            .map_err(|error| error.to_string())?;
        let state = status["state"].as_str().unwrap_or("");
        if matches!(state, "queued" | "working") {
            continue;
        }
        if as_json {
            println!("{}", json!(status));
        } else if let Some(reply) = status["reply"].as_str() {
            println!("{}", plain(reply));
        }
        return Ok(exit_code(state));
    }
}

fn exit_code(state: &str) -> i32 {
    match state {
        "done" => 0,
        "needs-input" => 2,
        _ => 1,
    }
}

/// Reports on the data folder; `fix` reclaims the room deleted rows left, which
/// needs the app closed.
fn doctor(data_dir: &Path, fix: bool) -> Result<i32, String> {
    let database = perihelion_engine::database_path(data_dir);
    println!("Data folder: {}", data_dir.display());
    if !perihelion_engine::is_there(&database) {
        println!("Database: none yet");
        return Ok(0);
    }
    let size = |path: &Path| std::fs::metadata(path).map_or(0, |found| found.len());
    println!(
        "Database: {} ({} MB)",
        database.display(),
        size(&database) / 1_000_000
    );
    // With `fix` held until the end: no app writes under VACUUM.
    let claim = claim_app(data_dir).map_err(|error| error.to_string())?;
    let running = matches!(claim, AppClaim::Running);
    println!("Perihelion is {}", if running { "open" } else { "closed" });
    // Only looked at: an app started now opens as usual.
    let _claim = fix.then_some(claim);
    let engine = Engine::open_for_helper(data_dir)
        .map_err(|error| format!("The database can't be opened: {error}"))?;
    let mut code = 0;
    if let Err(error) = engine.settings() {
        println!("Settings: can't be read: {error}");
        code = 1;
    }
    let (check, free) = engine.store().health().map_err(|error| error.to_string())?;
    println!("Integrity: {check}");
    if check != "ok" {
        code = 1;
    }
    println!("Reclaimable: {} MB", free / 1_000_000);
    if fix {
        if running {
            return Err("Quit Perihelion first, then run perihelion doctor --fix.".into());
        }
        engine
            .store()
            .reclaim()
            .map_err(|error| format!("Couldn't reclaim space: {error}"))?;
        println!(
            "Reclaimed. The database is now {} MB.",
            size(&database) / 1_000_000
        );
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(words: &[&str], cwd: &Path) -> Option<Result<Parsed, String>> {
        let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        parse(&words, cwd, &|| Ok("from stdin".to_owned()))
    }

    #[test]
    fn commands_are_read_with_their_folder_resolved() {
        let folder = tempfile::tempdir().unwrap();
        let cwd = folder.path().canonicalize().unwrap();
        assert_eq!(parsed(&[], &cwd), None);
        assert_eq!(parsed(&["perihelion://new"], &cwd), None);
        assert_eq!(parsed(&["--version"], &cwd), Some(Ok(Parsed::Version)));
        assert_eq!(
            parsed(
                &["thread", "start", ".", "-", "--wait", "--provider", "codex"],
                &cwd
            ),
            Some(Ok(Parsed::Send {
                command: AppCommand::ThreadStart {
                    path: cwd.clone(),
                    prompt: "from stdin".into(),
                    title: None,
                    provider: Some("codex".into()),
                    model: None,
                    worktree: false,
                },
                wait: true,
                json: false,
            }))
        );
        assert_eq!(
            parsed(&["trace", "summary", "--limit", "5"], &cwd),
            Some(Ok(Parsed::Trace { limit: 5 }))
        );
        for bad in [
            &["trace", "summary", "--since", "30m"][..],
            &["trace", "summary", "--limit", "0"],
            &["trace"],
            &["thread", "start", "."],
            &["project", "add", "no-such-folder"],
            &["thread", "list", "--all"],
            &["thread", "send", "id", "hi", "--title"],
        ] {
            assert!(matches!(parsed(bad, &cwd), Some(Err(_))), "{bad:?}");
        }
    }

    #[test]
    fn a_waited_turn_says_how_it_ended_and_text_cannot_drive_the_terminal() {
        assert_eq!(
            ["done", "failed", "refused", "needs-input"].map(exit_code),
            [0, 1, 1, 2]
        );
        assert_eq!(plain("a\u{1b}[2J\n\tb\u{7}"), "a[2J\n\tb");
    }
}
