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

use crate::policy_cli::{self, PolicyCommand};

const USAGE: &str = "Usage:
  perihelion                              Open Perihelion
  perihelion app [FOLDER]                 Open a folder as a project in the app
  perihelion project add FOLDER           Add a project
  perihelion thread start FOLDER MESSAGE  Start a chat in a project (prints its id)
      [--title TITLE] [--provider ID] [--model ID] [--option id=value]
      [--worktree [BASE]] [--wait] [--json]
  perihelion thread send ID MESSAGE       Send a message, or answer the waiting question
      [--fresh] [--wait] [--json]
  perihelion thread configure ID          Print a chat's agent, or set it
      [--provider ID --model ID [--option id=value]] [--json]
  perihelion thread show ID [--json]
  perihelion thread list [--json]
  perihelion thread settle ID
  perihelion thread unsettle ID
  perihelion doctor [--fix] [--dry-run]   Check the database; --fix reclaims space
  perihelion trace summary [--since 30m] [--limit N]
                                          Summarize local diagnostics: counts and latency
  perihelion triage [--agent claude|codex|antigravity] [--model ID]
                                          Look into a problem with an agent in this terminal
  perihelion policy show                  The managed policy on this machine
  perihelion policy check FILE            Validate a policy file before deploying it
  perihelion policy settings              The settings a policy can manage
  perihelion policy sign FILE --key KEY --url URL
                                          Print a policy signed to be published at URL
  perihelion policy templates DIR [--policy FILE]
                                          Write the macOS configuration profile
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
        dry_run: bool,
    },
    Trace {
        limit: usize,
        /// Minutes back, and the words for it.
        since: Option<(u32, String)>,
    },
    Triage {
        agent: Option<String>,
        model: Option<String>,
    },
    Policy(PolicyCommand),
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
            | "triage"
            | "policy"
            | "help"
            | "--help"
            | "-h"
            | "--version"
            | "-V"
    ) {
        // Anything else must not start the app: only its own links, a path that
        // is there, and what macOS adds (`-psn_…`) do.
        let link = format!("{}:", perihelion_engine::LINK_SCHEME);
        let opens = command.starts_with("-psn_")
            || command.starts_with(&link)
            || (!command.starts_with('-') && cwd.join(command).exists());
        return (!opens).then(|| Err(format!("Unknown command {command}.\n\n{USAGE}")));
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
    let (mut fresh, mut dry_run) = (false, false);
    let (mut since, mut agent) = (None, None);
    let (mut key, mut url, mut policy) = (None, None, None);
    let (mut title, mut provider, mut model) = (None, None, None);
    let mut options: Vec<(String, String)> = Vec::new();
    // Where a word after `--worktree` landed: it is the base when it is one too many.
    let mut base_at = None;
    let mut rest = rest.iter().peekable();
    while let Some(word) = rest.next() {
        if word == "--worktree" {
            worktree = true;
            if rest.peek().is_some_and(|next| !next.starts_with("--")) {
                base_at = Some(words.len());
            }
            continue;
        }
        let mut value = || {
            rest.next()
                .cloned()
                .ok_or_else(|| format!("{word} needs a value."))
        };
        match word.as_str() {
            "--wait" => wait = true,
            "--json" => json = true,
            "--fix" => fix = true,
            "--fresh" => fresh = true,
            "--option" => {
                let entry = value()?;
                let (id, value) = entry
                    .split_once('=')
                    .map(|(id, value)| (id.trim(), value.trim()))
                    .filter(|(id, value)| !id.is_empty() && !value.is_empty())
                    .ok_or_else(|| format!("--option '{entry}' is not id=value."))?;
                if options.iter().any(|(known, _)| known == id) {
                    return Err(format!("--option {id} is given more than once."));
                }
                options.push((id.to_owned(), value.to_owned()));
            }
            "--title" => title = Some(value()?),
            "--limit" => {
                limit = (value()?.parse().ok())
                    .filter(|limit| *limit > 0)
                    .ok_or("--limit needs a number above 0.")?;
            }
            "--since" => since = Some(duration(&value()?)?),
            "--dry-run" => dry_run = true,
            "--agent" => agent = Some(value()?),
            "--key" => key = Some(value()?),
            "--url" => url = Some(value()?),
            "--policy" => policy = Some(value()?),
            "--provider" => provider = Some(value()?),
            "--model" => model = Some(value()?),
            "--help" | "-h" => return Ok(Parsed::Help),
            flag if flag.starts_with("--") => {
                return Err(format!("Unknown option {flag}.\n\n{USAGE}"));
            }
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
    let mut base = None;
    if command == "thread"
        && words.first() == Some(&"start")
        && words.len() == 4
        && let Some(at) = base_at.filter(|at| *at < words.len())
    {
        base = Some(words.remove(at).to_owned());
    }
    // As T3 Code: options are a model's, so both are named.
    let sets = matches!(words.first(), Some(&"start" | &"configure"));
    if command == "thread" && sets {
        if !options.is_empty() && (provider.is_none() || model.is_none()) {
            return Err("--option needs --provider and --model.".into());
        }
        if words.first() == Some(&"configure") && provider.is_some() != model.is_some() {
            return Err("--provider and --model go together.".into());
        }
    }
    let command = match (command, words.as_slice()) {
        ("help" | "--help" | "-h", _) => return Ok(Parsed::Help),
        ("--version" | "-V", _) => return Ok(Parsed::Version),
        ("doctor", []) => return Ok(Parsed::Doctor { fix, dry_run }),
        ("trace", ["summary"]) => return Ok(Parsed::Trace { limit, since }),
        ("triage", []) => return Ok(Parsed::Triage { agent, model }),
        ("policy", words) => {
            return policy_cli::read(words, cwd, key, url, policy)
                .unwrap_or_else(|| Err(format!("That command is not complete.\n\n{USAGE}")))
                .map(Parsed::Policy);
        }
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
            base,
            options,
        },
        ("thread", ["send", chat, prompt]) => AppCommand::ThreadSend {
            id: id(chat),
            prompt: message(prompt)?,
            fresh,
        },
        ("thread", ["configure", chat]) => AppCommand::ThreadConfigure {
            id: id(chat),
            provider,
            model,
            options,
        },
        ("thread", ["unsettle", chat]) => AppCommand::ThreadUnsettle { id: id(chat) },
        ("thread", ["show", chat]) => AppCommand::ThreadShow { id: id(chat) },
        ("thread", ["list"]) => AppCommand::ThreadList,
        ("thread", ["settle", chat]) => AppCommand::ThreadSettle { id: id(chat) },
        _ => return Err(format!("That command is not complete.\n\n{USAGE}")),
    };
    Ok(Parsed::Send {
        command,
        wait,
        json,
    })
}

/// `30m`, `2h` or `1d` as minutes, with the words for it.
fn duration(text: &str) -> Result<(u32, String), String> {
    let split = text.len().saturating_sub(1);
    let minutes = (text.get(..split).and_then(|n| n.parse::<u32>().ok()))
        .filter(|n| *n > 0)
        .and_then(|n| match text.get(split..)? {
            "s" => Some(n.div_ceil(60)),
            "m" => Some(n),
            "h" => n.checked_mul(60),
            "d" => n.checked_mul(24 * 60),
            _ => None,
        })
        .ok_or("--since needs a time such as 30m, 2h or 1d.")?;
    Ok((minutes, text.to_owned()))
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
        Parsed::Doctor { fix, dry_run } => doctor(data_dir, fix, dry_run).map(Some),
        Parsed::Policy(command) => policy_cli::run(data_dir, &command).map(Some),
        Parsed::Triage { agent, model } => {
            crate::triage_cli::run(data_dir, agent.as_deref(), model.as_deref()).map(Some)
        }
        Parsed::Trace { limit, since } => trace_summary(
            data_dir,
            limit,
            since
                .as_ref()
                .map(|(minutes, words)| (*minutes, words.as_str())),
        )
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
        AppCommand::ThreadSend { .. } if answer["delivery"] == "answered" => {
            println!("Answered.");
        }
        AppCommand::ThreadSettle { .. } => println!("Settled."),
        AppCommand::ThreadUnsettle { .. } => println!("Unsettled."),
        AppCommand::ThreadConfigure { .. } => {
            let mut line = format!(
                "{}/{}",
                answer["instanceId"]
                    .as_str()
                    .map_or("default".into(), plain),
                answer["model"].as_str().map_or("default".into(), plain),
            );
            for option in answer["options"].as_array().into_iter().flatten() {
                line += &format!("  {}={}", text(option, "id"), text(option, "value"));
            }
            println!("{line}");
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
/// needs the app closed. A dry run only says what it would reclaim.
fn doctor(data_dir: &Path, fix: bool, dry_run: bool) -> Result<i32, String> {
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
    // A dry run only reads: opening the engine would migrate the database.
    if dry_run {
        let (check, free) = perihelion_engine::health_read_only(&database)
            .map_err(|error| format!("The database can't be opened: {error}"))?;
        println!("Integrity: {check}");
        println!("Reclaimable: {} MB", free / 1_000_000);
        if free > 0 {
            println!("--fix would reclaim it, with Perihelion closed.");
        }
        println!("Dry run: nothing changed.");
        return Ok(i32::from(check != "ok"));
    }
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
                    base: None,
                    options: Vec::new(),
                },
                wait: true,
                json: false,
            }))
        );
        assert_eq!(
            parsed(&["trace", "summary", "--limit", "5"], &cwd),
            Some(Ok(Parsed::Trace {
                limit: 5,
                since: None
            }))
        );
        assert_eq!(
            parsed(&["trace", "summary", "--since", "2h"], &cwd),
            Some(Ok(Parsed::Trace {
                limit: 25,
                since: Some((120, "2h".into()))
            }))
        );
        assert_eq!(
            parsed(&["doctor", "--fix", "--dry-run"], &cwd),
            Some(Ok(Parsed::Doctor {
                fix: true,
                dry_run: true
            }))
        );
        assert_eq!(
            parsed(&["triage", "--agent", "codex"], &cwd),
            Some(Ok(Parsed::Triage {
                agent: Some("codex".into()),
                model: None
            }))
        );
        for bad in [
            &["trace", "summary", "--since", "soon"][..],
            &["trace", "summary", "--since", "0m"],
            &["triage", "now"],
            &["trace", "summary", "--limit", "0"],
            &["trace"],
            &["thread", "start", "."],
            &["project", "add", "no-such-folder"],
            &["thread", "list", "--all"],
            &["thread", "send", "id", "hi", "--title"],
            &["thread", "start", ".", "hi", "--option", "effort=high"],
            &["thread", "configure", "id", "--model", "m"],
            &["thread", "configure", "id", "--option", "effort"],
            &["policy"],
            &["policy", "sign", "p.json", "--url", "https://a.example"],
            &["policy", "templates", ""],
            &["thred"],
            &["--frobnicate"],
        ] {
            assert!(matches!(parsed(bad, &cwd), Some(Err(_))), "{bad:?}");
        }
    }

    #[test]
    fn a_worktree_base_and_model_options_are_read_wherever_they_stand() {
        let folder = tempfile::tempdir().unwrap();
        let cwd = folder.path().canonicalize().unwrap();
        let started = |words: &[&str]| match parsed(words, &cwd) {
            Some(Ok(Parsed::Send {
                command:
                    AppCommand::ThreadStart {
                        prompt,
                        worktree,
                        base,
                        options,
                        ..
                    },
                ..
            })) => (prompt, worktree, base, options.len()),
            other => panic!("{words:?}: {other:?}"),
        };
        for words in [
            &["thread", "start", ".", "hi", "--worktree", "main"][..],
            &["thread", "start", "--worktree", "main", ".", "hi"],
        ] {
            assert_eq!(started(words), ("hi".into(), true, Some("main".into()), 0));
        }
        for words in [
            &["thread", "start", ".", "--worktree", "hi"][..],
            &["thread", "start", "--worktree", ".", "hi"],
            &["thread", "start", ".", "hi", "--worktree", "--wait"],
        ] {
            assert_eq!(started(words), ("hi".into(), true, None, 0));
        }
        let with_options = [
            "thread",
            "start",
            ".",
            "hi",
            "--provider",
            "codex",
            "--model",
            "m",
            "--option",
            "effort=high",
        ];
        assert_eq!(started(&with_options), ("hi".into(), false, None, 1));
        for words in [
            &["thread", "send", "id", "hi", "--fresh"][..],
            &["thread", "configure", "id"],
            &["thread", "unsettle", "id"],
        ] {
            assert!(matches!(parsed(words, &cwd), Some(Ok(_))), "{words:?}");
        }
        assert_eq!(parsed(&["-psn_0_1"], &cwd), None);
        std::fs::write(cwd.join("page.html"), "").unwrap();
        assert_eq!(parsed(&["page.html"], &cwd), None);
        for bad in ["-v", "nothing:here", "no/such/path", "-"] {
            assert!(matches!(parsed(&[bad], &cwd), Some(Err(_))), "{bad}");
        }
    }

    #[test]
    fn a_dry_run_leaves_the_database_as_it_is() {
        let data = tempfile::tempdir().unwrap();
        let database = perihelion_engine::database_path(data.path());
        // No tables and no version: opening it any other way would migrate it.
        std::fs::write(&database, "").unwrap();
        assert_eq!(doctor(data.path(), false, true), Ok(0));
        assert_eq!(std::fs::metadata(&database).unwrap().len(), 0);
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
