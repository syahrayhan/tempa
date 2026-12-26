//! Integration-style tests that run real child processes in a pty.

use std::time::{Duration, Instant};

use async_channel::Receiver;

use super::*;
use crate::screen::{Row, StyledRun, TermColor, ansi_palette};

// Generous, because a loaded CI runner can take seconds to start a shell; a
// passing test never waits this long.
const TIMEOUT: Duration = Duration::from_secs(30);

fn sh_config(script: &str) -> TerminalConfig {
    TerminalConfig {
        program: Some("/bin/sh".into()),
        args: vec!["-c".into(), script.into()],
        ..TerminalConfig::default()
    }
}

fn spawn_script(script: &str) -> (Terminal, Receiver<TerminalEvent>) {
    Terminal::spawn(sh_config(script)).expect("spawn")
}

/// Polls `check` until it returns true or the deadline passes.
fn wait_until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if check() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

fn wait_for_text(term: &Terminal, needle: &str) {
    wait_until(&format!("{needle:?} on screen"), || {
        term.text_contents().contains(needle)
    });
}

fn wait_for_line(term: &Terminal, line: &str) {
    wait_until(&format!("line {line:?} on screen"), || {
        term.text_contents().lines().any(|l| l.trim() == line)
    });
}

fn wait_for_exit(rx: &Receiver<TerminalEvent>) -> Option<i32> {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(TerminalEvent::Exited { code }) => return code,
            Ok(_) => {}
            Err(_) => thread::sleep(Duration::from_millis(10)),
        }
    }
    panic!("timed out waiting for the Exited event");
}

fn run(text: &str, fg: TermColor, bold: bool) -> StyledRun {
    StyledRun {
        text: text.into(),
        fg,
        bold,
        ..StyledRun::default()
    }
}

#[test]
fn prints_output_lines() {
    let (term, rx) = spawn_script("printf 'hello\\nworld\\n'");
    wait_for_text(&term, "world");
    let text = term.text_contents();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(&lines[..2], ["hello", "world"], "screen was {text:?}");
    // The reader notified the GUI.
    wait_until("a wakeup event", || {
        matches!(rx.try_recv(), Ok(TerminalEvent::Wakeup))
    });
}

#[test]
fn sgr_colours_and_bold_become_runs() {
    let (term, _rx) = spawn_script("printf '\\033[1;31mred\\033[0m plain'");
    wait_for_text(&term, "plain");
    let screen = term.snapshot(0);
    assert_eq!(
        screen.rows[0],
        Row {
            runs: vec![
                run("red", TermColor::Indexed(1), true),
                run(" plain", TermColor::Default, false)
            ],
            wrapped: false,
        }
    );
}

#[test]
fn extended_colours_and_attributes() {
    let (term, _rx) = spawn_script("printf '\\033[38;5;200;48;2;1;2;3;3;4;2;7mx\\033[0m'");
    wait_for_text(&term, "x");
    let screen = term.snapshot(0);
    assert_eq!(
        screen.rows[0].runs,
        vec![StyledRun {
            text: "x".into(),
            fg: TermColor::Indexed(200),
            bg: TermColor::Rgb(1, 2, 3),
            bold: false,
            italic: true,
            underline: true,
            inverse: true,
            dim: true,
        }]
    );
}

#[test]
fn wide_characters_appear_once_and_blanks_are_trimmed() {
    let (term, _rx) = spawn_script("printf 'a\u{65e5}\u{672c}b   '");
    wait_for_text(&term, "b");
    let screen = term.snapshot(0);
    assert_eq!(screen.rows[0].text(), "a\u{65e5}\u{672c}b");
    assert_eq!(screen.rows[0].runs.len(), 1);
    assert!(screen.rows[1].runs.is_empty());
}

#[test]
fn interactive_shell_receives_input() {
    let (term, _rx) = Terminal::spawn(TerminalConfig {
        program: Some("/bin/sh".into()),
        ..TerminalConfig::default()
    })
    .expect("spawn");
    term.write_str("echo $((6*7))\n").unwrap();
    wait_for_line(&term, "42");
    term.kill();
}

#[cfg(unix)]
#[test]
fn a_shell_runs_a_program_until_its_prompt_is_back() {
    let (term, _rx) = Terminal::spawn(TerminalConfig {
        program: Some("/bin/sh".into()),
        args: vec!["-i".into()],
        ..TerminalConfig::default()
    })
    .expect("spawn");
    term.write_str("echo re''ady\n").unwrap();
    wait_for_line(&term, "ready");
    wait_until("the prompt", || !term.runs_program());
    term.write_str("sleep 30\n").unwrap();
    wait_until("sleep to start", || term.runs_program());
    term.write(b"\x03").unwrap();
    wait_until("the prompt again", || !term.runs_program());
}

#[test]
fn resize_updates_pty_and_screen() {
    let (term, _rx) = Terminal::spawn(TerminalConfig {
        program: Some("/bin/sh".into()),
        rows: 24,
        cols: 80,
        ..TerminalConfig::default()
    })
    .expect("spawn");
    term.write_str("stty size\n").unwrap();
    wait_for_line(&term, "24 80");

    term.resize(30, 100).unwrap();
    let screen = term.snapshot(0);
    assert_eq!((screen.rows.len(), screen.cols), (30, 100));
    term.write_str("stty size\n").unwrap();
    wait_for_line(&term, "30 100");
    term.kill();
}

#[test]
fn exit_code_is_reported() {
    let (term, rx) = spawn_script("printf done; exit 7");
    assert_eq!(wait_for_exit(&rx), Some(7));
    assert!(!term.is_alive());
    // Output printed before the exit was processed before the event.
    assert!(term.text_contents().contains("done"));
}

#[test]
fn scrollback_offset_returns_older_lines() {
    let (term, _rx) = Terminal::spawn(TerminalConfig {
        rows: 5,
        ..sh_config("i=1; while [ $i -le 30 ]; do echo line$i; i=$((i+1)); done")
    })
    .expect("spawn");
    wait_for_text(&term, "line30");

    let live = term.snapshot(0);
    assert_eq!(live.rows.len(), 5);
    assert!(
        live.total_scrollback >= 25,
        "scrollback {}",
        live.total_scrollback
    );
    assert!(live.rows.iter().all(|row| !row.text().contains("line1")));

    let back = term.snapshot(live.total_scrollback);
    assert_eq!(back.rows[0].text(), "line1");
    assert!(back.cursor.is_none(), "cursor should be scrolled away");

    // Offsets past the history are clamped.
    assert_eq!(term.snapshot(usize::MAX).rows, back.rows);

    let mid = term.snapshot(10);
    let first = mid.rows[0].text();
    assert!(
        first.starts_with("line") && first != "line1",
        "got {first:?}"
    );
}

#[test]
fn cursor_visibility_follows_application() {
    let (term, _rx) = spawn_script("printf 'ab\\033[?25l'");
    wait_until("cursor hidden", || term.snapshot(0).cursor.is_none());

    let (term, _rx) = spawn_script("printf 'ab'; sleep 5");
    wait_until("cursor shown", || term.snapshot(0).cursor == Some((0, 2)));
    term.kill();
}

#[test]
fn title_is_reported() {
    let (term, rx) = spawn_script("printf '\\033]0;my title\\007'; sleep 5");
    wait_until(
        "title event",
        || matches!(rx.try_recv(), Ok(TerminalEvent::Title(t)) if t == "my title"),
    );
    assert_eq!(term.snapshot(0).title.as_deref(), Some("my title"));
    term.kill();
}

#[test]
fn bell_is_reported() {
    let (term, rx) = spawn_script("printf '\\007'; sleep 5");
    wait_until("bell event", || {
        matches!(rx.try_recv(), Ok(TerminalEvent::Bell))
    });
    term.kill();
}

#[test]
fn app_cursor_mode_follows_application() {
    let (term, _rx) = spawn_script("printf '\\033[?1h'; sleep 5");
    wait_until("application cursor mode", || term.app_cursor_mode());
    term.kill();
}

#[test]
fn paste_is_bracketed_only_when_enabled() {
    // `cat -v` makes the escape bytes visible.
    let (term, _rx) = spawn_script("printf '\\033[?2004h'; exec cat -v");
    wait_until("bracketed paste mode", || {
        lock(&term.inner.term)
            .mode()
            .contains(TermMode::BRACKETED_PASTE)
    });
    term.paste("hi").unwrap();
    wait_for_text(&term, "^[[200~hi^[[201~");
    term.kill();

    let (term, _rx) = spawn_script("exec cat -v");
    term.paste("one\ntwo\n").unwrap();
    wait_for_text(&term, "one");
    wait_for_text(&term, "two");
    assert!(!term.text_contents().contains("200~"));
    term.kill();
}

#[test]
fn child_sees_term_and_custom_env() {
    let (term, _rx) = Terminal::spawn(TerminalConfig {
        env: vec![("PERIHELION_TEST".into(), "yes".into())],
        ..sh_config("echo $TERM/$COLORTERM/$PERIHELION_TEST")
    })
    .expect("spawn");
    wait_for_text(&term, "xterm-256color/truecolor/yes");
}

#[test]
fn env_remove_unsets_inherited_variable() {
    assert!(std::env::var_os("HOME").is_some(), "test needs HOME set");
    let (term, _rx) = Terminal::spawn(TerminalConfig {
        env_remove: vec!["HOME".into()],
        ..sh_config("echo home=[${HOME-unset}]")
    })
    .expect("spawn");
    wait_for_text(&term, "home=[unset]");
}

#[test]
fn kill_terminates_a_running_child() {
    let (term, rx) = spawn_script("sleep 30");
    assert!(term.is_alive());
    let started = Instant::now();
    term.kill();
    wait_until("the child to die", || !term.is_alive());
    assert!(started.elapsed() < Duration::from_secs(5));
    wait_for_exit(&rx);
}

#[test]
fn dropping_the_last_handle_kills_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    let (term, _rx) = Terminal::spawn(TerminalConfig {
        cwd: dir.path().to_path_buf(),
        ..sh_config("echo $$ > pid; exec sleep 30")
    })
    .expect("spawn");
    wait_until("the pid file", || {
        std::fs::read_to_string(&pid_file).is_ok_and(|s| s.ends_with('\n'))
    });
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let clone = term.clone();
    drop(term);
    // A clone keeps the session alive.
    thread::sleep(Duration::from_millis(200));
    assert!(clone.is_alive());
    drop(clone);

    wait_until("the child to be gone", || {
        // SAFETY: signal 0 only checks for existence of the process.
        unsafe { libc::kill(pid, 0) != 0 }
    });
}

#[test]
fn ansi_palette_spot_checks() {
    assert_eq!(ansi_palette(0), (0, 0, 0));
    assert_eq!(ansi_palette(1), (205, 0, 0));
    assert_eq!(ansi_palette(15), (255, 255, 255));
    assert_eq!(ansi_palette(16), (0, 0, 0));
    assert_eq!(ansi_palette(21), (0, 0, 255));
    assert_eq!(ansi_palette(196), (255, 0, 0));
    assert_eq!(ansi_palette(231), (255, 255, 255));
    assert_eq!(ansi_palette(232), (8, 8, 8));
    assert_eq!(ansi_palette(255), (238, 238, 238));
}

#[test]
fn all_text_joins_soft_wrapped_lines_and_includes_scrollback() {
    let config = TerminalConfig {
        rows: 4,
        cols: 10,
        ..sh_config("printf 'first\\nabcdefghijklmnop\\n'; seq 1 20; echo done")
    };
    let (term, _rx) = Terminal::spawn(config).expect("spawn");
    wait_for_line(&term, "done");
    let text = term.all_text();
    assert!(text.starts_with("first\nabcdefghijklmnop\n1\n"), "{text:?}");
    assert!(text.ends_with("\n20\ndone"), "{text:?}");
}

#[test]
fn recent_text_reaches_into_scrollback() {
    let (term, rx) = spawn_script("i=1; while [ $i -le 60 ]; do echo line$i; i=$((i+1)); done");
    wait_for_exit(&rx);
    wait_for_text(&term, "line60");
    let recent = term.recent_text(40);
    let lines: Vec<&str> = recent.lines().collect();
    assert_eq!(lines.len(), 40, "got {recent:?}");
    assert_eq!(lines.first(), Some(&"line21"));
    assert_eq!(lines.last(), Some(&"line60"));
    // More than there is gives everything from the first line.
    assert!(term.recent_text(10_000).starts_with("line1\n"));
}

#[cfg(unix)]
#[test]
fn an_empty_browser_stays_set() {
    let config = TerminalConfig {
        env: vec![("BROWSER".into(), String::new())],
        ..sh_config("printf '<%s>' \"${BROWSER-unset}\"")
    };
    let (term, _rx) = Terminal::spawn(config).expect("spawn");
    wait_for_text(&term, "<>");
}

#[test]
fn fish_skips_its_terminal_query_unless_the_user_chose() {
    for (set, expected) in [
        ("", "<no-query-term>"),
        ("qmark-noglob", "<qmark-noglob,no-query-term>"),
        ("query-term", "<query-term>"),
    ] {
        let config = TerminalConfig {
            env: vec![("fish_features".into(), set.into())],
            ..sh_config("printf '<%s>' \"$fish_features\"")
        };
        let (term, _rx) = Terminal::spawn(config).expect("spawn");
        wait_for_text(&term, expected);
    }
}

#[test]
fn a_missing_folder_is_not_replaced_by_another() {
    let config = TerminalConfig {
        cwd: "/no/such/folder".into(),
        ..sh_config("pwd")
    };
    let error = Terminal::spawn(config).expect_err("no terminal");
    assert!(error.to_string().contains("/no/such/folder is missing"));
}

#[test]
fn a_pinned_line_keeps_to_its_text_and_goes_with_it() {
    let mut config = sh_config(
        "echo needle; seq 1 80; echo ready; read a; seq 81 90; echo more; read b; seq 91 300; echo end; sleep 30",
    );
    config.scrollback = 100;
    let (term, _rx) = Terminal::spawn(config).expect("spawn");
    wait_for_line(&term, "ready");
    // The history is full from the second batch on, so the lines move up.
    term.write(b"\n").unwrap();
    wait_for_line(&term, "more");
    let matches = term.matches(|row| usize::from(row == "90"));
    let line = matches.found[0].0;
    term.pin(line, &matches);
    assert_eq!(term.snapshot(0).pinned_line, Some(line));
    term.write(b"\n").unwrap();
    wait_for_line(&term, "end");
    assert_eq!(term.snapshot(0).pinned_line, None, "its line has gone");

    let mut matches = term.matches(|row| usize::from(row == "250"));
    let line = matches.found[0].0;
    matches.rows[line] = "not what it reads".into();
    term.pin(line, &matches);
    assert_eq!(term.snapshot(0).pinned_line, None);
    let matches = term.matches(|row| usize::from(row == "250"));
    term.pin(line, &matches);
    term.write(b"\n").unwrap();
    wait_until("the lines moved", || {
        term.snapshot(0).pinned_line.is_some_and(|now| now < line)
    });
    let now = term.snapshot(0).pinned_line.unwrap();
    assert_eq!(term.matches(|_| 0).rows[now], "250");
}

#[test]
fn a_row_is_pinned_where_output_moved_it_since_the_search() {
    let mut config = sh_config(
        "seq 1 300; echo ready; read a; seq 301 320; echo more; read b; seq 321 340; echo end; sleep 30",
    );
    config.scrollback = 100;
    let (term, _rx) = Terminal::spawn(config).expect("spawn");
    wait_for_line(&term, "ready");
    let pinned_text = || {
        let line = term.snapshot(0).pinned_line?;
        Some(term.matches(|_| 0).rows[line].clone())
    };

    // First without a pinned row, then from one to another.
    let first = term.matches(|row| usize::from(row == "290"));
    assert_eq!(term.snapshot(0).pinned_line, None, "nothing is pinned yet");
    term.write(b"\n").unwrap();
    wait_for_line(&term, "more");
    term.pin(first.found[0].0, &first);
    assert_eq!(pinned_text().as_deref(), Some("290"));

    let second = term.matches(|row| usize::from(row == "300"));
    assert_eq!(
        second.pinned.map(|line| second.rows[line].as_str()),
        Some("290")
    );
    term.write(b"\n").unwrap();
    wait_for_line(&term, "end");
    term.pin(second.found[0].0, &second);
    assert_eq!(pinned_text().as_deref(), Some("300"));
}

#[test]
fn a_row_in_the_middle_of_a_wrapped_line_is_pinned_itself() {
    let config = sh_config("printf 'x%.0s' $(seq 1 200); echo needle; echo ready; sleep 30");
    let (term, _rx) = Terminal::spawn(config).expect("spawn");
    wait_for_line(&term, "ready");
    let matches = term.matches(|row| usize::from(row.contains("needle")));
    let line = matches.found[0].0;
    assert!(line > 0, "the line wraps");
    term.pin(line, &matches);
    assert_eq!(term.snapshot(0).pinned_line, Some(line));
}
