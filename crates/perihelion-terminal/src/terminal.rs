//! PTY-backed terminal: child process, reader thread and emulator state.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::Duration;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::{Processor, Timeout};
use anyhow::{Context, Result};
use async_channel::{Receiver, Sender, TrySendError};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::screen::{
    Screen, all_text, anchor, build_screen, pin_row, pinned, recent_lines, row_texts,
};

/// Capacity of the event channel. Wakeups are coalesced, so it only needs to
/// hold the occasional title, bell and exit event.
const EVENT_CHANNEL_CAPACITY: usize = 256;

/// How long the exit notification waits for the reader to drain the last
/// output after the child has exited.
const EXIT_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

/// How long [`Terminal::kill`] waits after SIGHUP before sending SIGKILL.
#[cfg(unix)]
const KILL_ESCALATION: Duration = Duration::from_secs(1);

/// How to start a terminal.
#[derive(Debug, Clone)]
pub struct TerminalConfig {
    /// Working directory of the child. Defaults to the current directory.
    pub cwd: PathBuf,
    /// Program to run. `None` runs `$SHELL` (or `/bin/zsh` when unset) as a
    /// login shell, i.e. with `-l` before [`args`](Self::args).
    pub program: Option<String>,
    /// Arguments passed to the program.
    pub args: Vec<String>,
    /// Extra environment variables. They are applied after the defaults
    /// `TERM=xterm-256color` and `COLORTERM=truecolor` and may override them.
    pub env: Vec<(String, String)>,
    /// Variables removed from the inherited environment before [`env`](Self::env)
    /// is applied, so an entry in both lists ends up set.
    pub env_remove: Vec<String>,
    /// Initial height in rows.
    pub rows: u16,
    /// Initial width in columns.
    pub cols: u16,
    /// Maximum number of history lines kept above the screen.
    pub scrollback: usize,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            program: None,
            args: Vec::new(),
            env: Vec::new(),
            env_remove: Vec::new(),
            rows: 24,
            cols: 80,
            scrollback: 5_000,
        }
    }
}

/// What [`Terminal::matches`] found in a copy of the retained rows.
pub struct Matches {
    /// `(line, nth)` with line 0 the oldest row, top to bottom.
    pub found: Vec<(usize, usize)>,
    /// Where the pinned line was when the rows were copied.
    pub pinned: Option<usize>,
    /// The rows searched.
    pub rows: Vec<String>,
    /// Where a row followed since the copy was in it.
    anchor: Option<usize>,
}

/// Something the GUI should react to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    /// The screen content changed. Call [`Terminal::snapshot`] to redraw.
    ///
    /// Wakeups are coalesced: after one is queued no further one is sent
    /// until [`Terminal::snapshot`] has been called, so a consumer must
    /// snapshot after each wakeup to keep receiving them.
    Wakeup,
    /// The application set the window title. An empty string means the title
    /// was reset.
    Title(String),
    /// The application rang the bell.
    Bell,
    /// The child process exited and its output has been processed.
    /// `code` is `None` when it was terminated by a signal.
    Exited {
        /// Exit code of the child.
        code: Option<i32>,
    },
}

/// A terminal session. Cloning is cheap and yields another handle to the same
/// session; when the last handle is dropped the child process is killed.
#[derive(Clone)]
pub struct Terminal {
    inner: Arc<Inner>,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Terminal>();
};

impl std::fmt::Debug for Terminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terminal")
            .field("alive", &self.is_alive())
            .finish_non_exhaustive()
    }
}

struct Inner {
    term: Arc<Mutex<Term<Proxy>>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    pid: Option<u32>,
    alive: Arc<AtomicBool>,
    wakeup_pending: Arc<AtomicBool>,
    title: Arc<Mutex<Option<String>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.kill();
    }
}

impl Inner {
    fn kill(&self) {
        if !self.alive.load(Ordering::SeqCst) {
            return;
        }
        let _ = lock(&self.killer).kill();
        // A child that ignores SIGHUP would otherwise survive.
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            let alive = Arc::clone(&self.alive);
            thread::spawn(move || {
                let deadline = std::time::Instant::now() + KILL_ESCALATION;
                while alive.load(Ordering::SeqCst) {
                    if std::time::Instant::now() >= deadline {
                        // SAFETY: plain syscall; `pid` is our own child and
                        // `alive` is only cleared once it has been reaped.
                        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
                        return;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            });
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sets the coalescing flag and queues a wakeup when none is outstanding.
#[derive(Clone)]
struct Notifier {
    tx: Sender<TerminalEvent>,
    pending: Arc<AtomicBool>,
}

impl Notifier {
    fn wakeup(&self) {
        if !self.pending.swap(true, Ordering::SeqCst)
            && let Err(TrySendError::Full(_)) = self.tx.try_send(TerminalEvent::Wakeup)
        {
            // The channel is full of unread events; allow the next output to
            // queue a wakeup again.
            self.pending.store(false, Ordering::SeqCst);
        }
    }
}

/// Receives emulator events: answers to the child and GUI notifications.
struct Proxy {
    tx: Sender<TerminalEvent>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    title: Arc<Mutex<Option<String>>>,
}

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        match event {
            // Replies to queries such as cursor position or device status.
            Event::PtyWrite(text) => {
                let mut writer = lock(&self.writer);
                if let Err(err) = writer
                    .write_all(text.as_bytes())
                    .and_then(|()| writer.flush())
                {
                    log::debug!("terminal reply write failed: {err}");
                }
            }
            Event::Title(title) => {
                *lock(&self.title) = Some(title.clone());
                let _ = self.tx.try_send(TerminalEvent::Title(title));
            }
            Event::ResetTitle => {
                *lock(&self.title) = None;
                let _ = self.tx.try_send(TerminalEvent::Title(String::new()));
            }
            Event::Bell => {
                let _ = self.tx.try_send(TerminalEvent::Bell);
            }
            // Wakeups are generated by the reader thread, the child exit by
            // the waiter thread; clipboard, colour and size queries are not
            // supported.
            _ => {}
        }
    }
}

/// Dimensions handed to the emulator.
struct Size {
    rows: usize,
    cols: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Synchronized updates (DEC mode 2026) are not honoured: the emulator
/// applies output immediately, so a lost end marker can never stall the
/// screen.
#[derive(Default)]
struct NoSync;

impl Timeout for NoSync {
    fn set_timeout(&mut self, _duration: Duration) {}
    fn clear_timeout(&mut self) {}
    fn pending_timeout(&self) -> bool {
        false
    }
}

fn default_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/zsh".to_string())
}

fn pty_size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

impl Terminal {
    /// Starts the child process in a new pseudo-terminal.
    ///
    /// The child gets `TERM=xterm-256color` and `COLORTERM=truecolor`.
    /// Returns the terminal and the channel on which it reports
    /// [`TerminalEvent`]s. Dropping the receiver is fine; events are then
    /// discarded.
    pub fn spawn(config: TerminalConfig) -> Result<(Terminal, Receiver<TerminalEvent>)> {
        // The pty library would start the child in the home folder instead.
        anyhow::ensure!(
            config.cwd.is_dir(),
            "the folder {} is missing",
            config.cwd.display()
        );
        let rows = config.rows.max(1);
        let cols = config.cols.max(1);

        let pair = native_pty_system()
            .openpty(pty_size(rows, cols))
            .context("failed to open a pty")?;

        let mut cmd = match &config.program {
            Some(program) => {
                let mut cmd = CommandBuilder::new(program);
                cmd.args(&config.args);
                cmd
            }
            None => {
                let mut cmd = CommandBuilder::new(default_shell());
                cmd.arg("-l");
                cmd.args(&config.args);
                cmd
            }
        };
        cmd.cwd(&config.cwd);
        for key in &config.env_remove {
            cmd.env_remove(key);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (key, value) in &config.env {
            cmd.env(key, value);
        }
        // fish 4.1+ can wait 10 s at startup for a reply to its terminal query.
        // Skip it unless the user already chose `query-term` or `no-query-term`.
        let fish = cmd
            .get_env("fish_features")
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if !fish.contains("query-term") {
            let fish = if fish.is_empty() {
                "no-query-term".to_string()
            } else {
                format!("{fish},no-query-term")
            };
            cmd.env("fish_features", fish);
        }

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .context("failed to spawn the child process")?;
        // Only the child may hold the slave side, or reads never see EOF.
        drop(pair.slave);

        let reader = pair
            .master
            .try_clone_reader()
            .context("failed to clone the pty reader")?;
        let writer: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(
            pair.master
                .take_writer()
                .context("failed to take the pty writer")?,
        ));

        let (tx, rx) = async_channel::bounded(EVENT_CHANNEL_CAPACITY);
        let title = Arc::new(Mutex::new(None));
        let alive = Arc::new(AtomicBool::new(true));
        let wakeup_pending = Arc::new(AtomicBool::new(false));
        let notifier = Notifier {
            tx: tx.clone(),
            pending: Arc::clone(&wakeup_pending),
        };

        let proxy = Proxy {
            tx: tx.clone(),
            writer: Arc::clone(&writer),
            title: Arc::clone(&title),
        };
        let term_config = TermConfig {
            scrolling_history: config.scrollback,
            ..TermConfig::default()
        };
        let term = Arc::new(Mutex::new(Term::new(
            term_config,
            &Size {
                rows: rows as usize,
                cols: cols as usize,
            },
            proxy,
        )));

        let (done_tx, done_rx) = mpsc::channel();
        let pid = child.process_id();
        let killer = child.clone_killer();

        {
            let term = Arc::clone(&term);
            let notifier = notifier.clone();
            thread::Builder::new()
                .name("perihelion-terminal-reader".into())
                .spawn(move || {
                    read_loop(reader, &term, &notifier);
                    let _ = done_tx.send(());
                })
                .context("failed to start the reader thread")?;
        }

        {
            let alive = Arc::clone(&alive);
            thread::Builder::new()
                .name("perihelion-terminal-waiter".into())
                .spawn(move || {
                    let status = child.wait();
                    alive.store(false, Ordering::SeqCst);
                    // Let the reader process the child's last output first.
                    let _ = done_rx.recv_timeout(EXIT_DRAIN_TIMEOUT);
                    notifier.wakeup();
                    let code = match status {
                        Ok(status) if status.signal().is_none() => Some(status.exit_code() as i32),
                        _ => None,
                    };
                    let exited = TerminalEvent::Exited { code };
                    if let Err(TrySendError::Full(event)) = tx.try_send(exited) {
                        let _ = tx.send_blocking(event);
                    }
                })
                .context("failed to start the waiter thread")?;
        }

        let terminal = Terminal {
            inner: Arc::new(Inner {
                term,
                writer,
                master: Mutex::new(pair.master),
                killer: Mutex::new(killer),
                pid,
                alive,
                wakeup_pending,
                title,
            }),
        };
        Ok((terminal, rx))
    }

    /// Sends raw bytes to the child, as if typed.
    pub fn write(&self, data: &[u8]) -> io::Result<()> {
        let mut writer = lock(&self.inner.writer);
        writer.write_all(data)?;
        writer.flush()
    }

    /// Sends text to the child, as if typed.
    pub fn write_str(&self, text: &str) -> io::Result<()> {
        self.write(text.as_bytes())
    }

    /// Pastes text. When the application enabled bracketed paste the text is
    /// wrapped in the paste markers (and any embedded end marker removed);
    /// otherwise line breaks are sent as carriage returns, like Enter.
    pub fn paste(&self, text: &str) -> io::Result<()> {
        if lock(&self.inner.term)
            .mode()
            .contains(TermMode::BRACKETED_PASTE)
        {
            let safe = text.replace("\x1b[201~", "");
            self.write(format!("\x1b[200~{safe}\x1b[201~").as_bytes())
        } else {
            self.write(text.replace("\r\n", "\r").replace('\n', "\r").as_bytes())
        }
    }

    /// Changes the terminal size, informing both the emulator and the child
    /// (which receives SIGWINCH). Sizes below 1 are raised to 1.
    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        let rows = rows.max(1);
        let cols = cols.max(1);
        lock(&self.inner.master)
            .resize(pty_size(rows, cols))
            .context("failed to resize the pty")?;
        lock(&self.inner.term).resize(Size {
            rows: rows as usize,
            cols: cols as usize,
        });
        Ok(())
    }

    /// Terminates the child: SIGHUP first, SIGKILL if it is still running
    /// after a second. Does nothing once the child has exited.
    pub fn kill(&self) {
        self.inner.kill();
    }

    /// The child's process number, where the platform gives one.
    pub fn pid(&self) -> Option<u32> {
        self.inner.pid
    }

    /// Whether the child process is still running.
    pub fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::SeqCst)
    }

    /// Whether the shell runs a program right now, not only shows its prompt.
    pub fn runs_program(&self) -> bool {
        #[cfg(unix)]
        {
            let front = lock(&self.inner.master).process_group_leader();
            self.is_alive()
                && front.is_some_and(|front| u32::try_from(front).ok() != self.inner.pid)
        }
        // shortcut: Windows has no foreground process to ask for, so nothing
        // counts as running there; look for child processes when it matters.
        #[cfg(not(unix))]
        false
    }

    /// Whether the application enabled application cursor keys (DECCKM).
    /// Pass the result to [`encode_key`](crate::encode_key).
    pub fn app_cursor_mode(&self) -> bool {
        lock(&self.inner.term).mode().contains(TermMode::APP_CURSOR)
    }

    /// Whether a full-screen program holds the alternate screen.
    pub fn alternate_screen(&self) -> bool {
        lock(&self.inner.term).mode().contains(TermMode::ALT_SCREEN)
    }

    /// Copies the screen for drawing, scrolled `scroll_offset` lines back into
    /// history (0 is the live screen; larger values are clamped to the
    /// available history, see [`Screen::total_scrollback`]).
    ///
    /// Also re-arms [`TerminalEvent::Wakeup`] notifications.
    pub fn snapshot(&self, scroll_offset: usize) -> Screen {
        // Clear before reading so output arriving meanwhile queues a new wakeup.
        self.inner.wakeup_pending.store(false, Ordering::SeqCst);
        let title = lock(&self.inner.title).clone();
        build_screen(&lock(&self.inner.term), scroll_offset, title)
    }

    /// The last `max_lines` lines of scrollback and screen as plain text,
    /// oldest first, without trailing spaces or trailing empty lines.
    pub fn recent_text(&self, max_lines: usize) -> String {
        recent_lines(&lock(&self.inner.term), max_lines).join("\n")
    }

    /// Searches scrollback and screen, each row by itself: a match does not run
    /// past a soft wrap, as in T3 Code. `count` tells how many a row's text has.
    pub fn matches(&self, count: impl Fn(&str) -> usize) -> Matches {
        // Drawing waits for the lock, so it is held for the copy alone.
        let (rows, pinned, anchor) = {
            let mut term = lock(&self.inner.term);
            (row_texts(&term), pinned(&term), anchor(&mut term))
        };
        let found = (rows.iter().enumerate())
            .flat_map(|(line, text)| (0..count(text)).map(move |nth| (line, nth)))
            .collect();
        Matches {
            found,
            pinned,
            rows,
            anchor,
        }
    }

    /// Follows `line` of `matches` through further output, for
    /// [`Screen::pinned_line`].
    pub fn pin(&self, line: usize, matches: &Matches) {
        if let Some(text) = matches.rows.get(line) {
            pin_row(&mut lock(&self.inner.term), line, matches.anchor, text);
        }
    }

    /// Everything retained, scrollback included, with soft-wrapped lines
    /// joined as they were printed.
    pub fn all_text(&self) -> String {
        all_text(&lock(&self.inner.term))
    }

    /// The visible screen as plain text: rows joined by `\n`, without
    /// trailing spaces and without trailing empty rows.
    pub fn text_contents(&self) -> String {
        let screen = build_screen(&lock(&self.inner.term), 0, None);
        let lines: Vec<String> = screen
            .rows
            .iter()
            .map(|row| row.text().trim_end().to_string())
            .collect();
        let end = lines
            .iter()
            .rposition(|line| !line.is_empty())
            .map_or(0, |last| last + 1);
        lines[..end].join("\n")
    }
}

fn read_loop(mut reader: Box<dyn Read + Send>, term: &Mutex<Term<Proxy>>, notifier: &Notifier) {
    let mut processor: Processor<NoSync> = Processor::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                processor.advance(&mut *lock(term), &buf[..n]);
                notifier.wakeup();
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            // EIO is how a pty reports that the child side has closed.
            Err(_) => break,
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
