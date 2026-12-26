//! `TerminalView`: a GPUI view that renders an embedded terminal.
//!
//! The view owns a [`perihelion_terminal::Terminal`] session. A background task
//! waits for the backend's events and re-snapshots the screen on each wakeup;
//! rendering draws that snapshot as one fixed-height row of styled text per
//! terminal row. The grid size follows the view's measured bounds, keyboard
//! input is encoded with [`encode_key`], and the mouse wheel scrolls the
//! scrollback.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use futures_lite::future::yield_now;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input as edit;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::*;
use perihelion_terminal::{
    Matches, Modifiers as KeyModifiers, Row, Screen, StyledRun, TermColor, Terminal,
    TerminalConfig, TerminalEvent, ansi_palette, encode_key,
};

mod find;

use crate::links::LinkOpener;
use crate::menus::{self, Entry};
use crate::theme::{Palette, palette};

actions!(
    perihelion_terminal,
    [
        SendTab,
        SendBackTab,
        CopyScreen,
        PasteClipboard,
        SendInterrupt,
        ScrollPageUp,
        ScrollPageDown,
        ScrollToStart,
        ScrollToLatest,
        // Their keys are in the shortcut list.
        NextTerminal,
        PreviousTerminal,
        SplitTerminal,
        SplitTerminalVertical
    ]
);

/// Key context of the terminal's focused region.
pub(crate) const KEY_CONTEXT: &str = "PerihelionTerminal";

/// Line height as a multiple of the font's ascent plus descent.
const LINE_SPACING: f32 = 1.15;

/// Opacity applied to dim text.
const DIM_OPACITY: f32 = 0.6;

/// Padding between the view's edge and the character grid.
const GRID_INSET: f32 = 6.;

/// Marks that the terminal key bindings are registered for this app.
struct BindingsInstalled;

impl Global for BindingsInstalled {}

/// Registers the key bindings that must reach the terminal instead of the
/// window's own handling: Tab (focus traversal), copy and paste, and ctrl-c
/// where the window binds it to copy. Bindings in the more specific
/// [`KEY_CONTEXT`] win over the window's. Done once per app.
fn install_bindings(cx: &mut App) {
    if cx.has_global::<BindingsInstalled>() {
        return;
    }
    cx.set_global(BindingsInstalled);
    cx.bind_keys(find::bindings());
    cx.bind_keys([
        KeyBinding::new("tab", SendTab, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", SendBackTab, Some(KEY_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", CopyScreen, Some(KEY_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-v", PasteClipboard, Some(KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-c", CopyScreen, Some(KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-v", PasteClipboard, Some(KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-c", SendInterrupt, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-pageup", ScrollPageUp, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-pagedown", ScrollPageDown, Some(KEY_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-home", ScrollToStart, Some(KEY_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-end", ScrollToLatest, Some(KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-home", ScrollToStart, Some(KEY_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-end", ScrollToLatest, Some(KEY_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-a", edit::SelectAll, Some(KEY_CONTEXT)),
        // Plain Ctrl+A stays "start of line" in the shell.
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-a", edit::SelectAll, Some(KEY_CONTEXT)),
    ]);
}

/// What the child process is doing.
enum Status {
    Running,
    /// The child exited; `None` when it was killed by a signal.
    Exited(Option<i32>),
    /// The session could not be started.
    Failed(SharedString),
}

/// Emitted once when the terminal's child process exits; `None` when it was
/// killed by a signal.
pub struct TerminalExited(pub Option<i32>);

/// "Add to chat" in the menu.
pub(crate) struct AddToChat(pub(crate) TerminalSelection);

/// The selected lines, numbered from the oldest one still kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TerminalSelection {
    pub(crate) line_start: usize,
    pub(crate) line_end: usize,
    pub(crate) text: String,
}

/// `text`, taken from grid rows `first..=last` of a view whose top row is line `top`.
fn numbered_selection(
    text: &str,
    top: usize,
    first: usize,
    last: usize,
) -> Option<TerminalSelection> {
    let lead = text.len() - text.trim_start_matches('\n').len();
    let trail = text.len() - text.trim_end_matches('\n').len();
    let text = text.trim_matches('\n');
    (!text.is_empty()).then(|| {
        let line_start = top + first + lead + 1;
        TerminalSelection {
            line_start,
            line_end: (top + last + 1).saturating_sub(trail).max(line_start),
            text: text.to_owned(),
        }
    })
}

/// A cell coordinate within the visible terminal grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct GridPoint {
    row: usize,
    col: usize,
}

/// An inclusive-to-exclusive text selection between two grid points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selection {
    anchor: GridPoint,
    head: GridPoint,
}

impl Selection {
    /// Returns the endpoints ordered from top-left to bottom-right.
    fn ordered(&self) -> (GridPoint, GridPoint) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

/// A GPUI view of an embedded terminal session.
pub struct TerminalView {
    cwd: PathBuf,
    /// `None` runs the user's login shell; otherwise the program and arguments.
    command: Option<(String, Vec<String>)>,
    /// Arguments after the login shell's `-l` when `command` is `None`, such
    /// as `-c <script>`.
    shell_args: Vec<String>,
    /// Name shown on the tab instead of a numbered "Shell", such as "Run".
    label: Option<SharedString>,
    /// Extra environment for the child.
    env: Vec<(String, String)>,
    /// Inherited variables removed from the child's environment.
    env_remove: Vec<String>,
    terminal: Option<Terminal>,
    /// Whether anything was typed or pasted into the running child.
    typed: bool,
    status: Status,
    screen: Screen,
    title: Option<SharedString>,
    /// How many history lines the view is scrolled back; 0 follows the output.
    scroll_offset: usize,
    /// Wheel movement not yet worth a whole line.
    scroll_remainder: Pixels,
    /// The grid size last applied to the terminal.
    grid: Option<(u16, u16)>,
    /// The grid size last measured while painting, so a frame that changes
    /// nothing schedules no work.
    measured_grid: Rc<Cell<Option<(u16, u16)>>>,
    /// Top-left window coordinate of the character grid, captured during prepaint.
    grid_origin: Rc<Cell<Point<Pixels>>>,
    /// Active text selection in grid coordinates, if any.
    selection: Option<Selection>,
    /// Whether a mouse drag selection is currently in progress.
    selecting: bool,
    /// Whether all retained output, scrollback included, is selected.
    all_selected: bool,
    /// When enabled (Interactive Auth Terminal), automatically opens newly
    /// printed sign-in URLs in the system browser after output settles.
    auto_open_urls: bool,
    /// The link under the last press, followed on release.
    pressed_link: Option<String>,
    link_opener: Option<LinkOpener>,
    /// Last URL auto-opened for the current process, to avoid opening it twice.
    last_auto_opened_url: Option<String>,
    /// Debounce task waiting for a streamed URL to finish printing.
    _url_open_task: Task<()>,
    find: Option<find::Find>,
    /// Whether the menu has "Add to chat": only the shells of a chat's folder do.
    to_chat: bool,
    focus_handle: FocusHandle,
    /// Around the screen and its find bar.
    pane: FocusHandle,
    /// Dropping the task stops listening, which ends it with the view or on
    /// restart.
    _events: Task<()>,
}

impl EventEmitter<TerminalExited> for TerminalView {}
impl EventEmitter<AddToChat> for TerminalView {}

impl TerminalView {
    /// Starts a login shell in `cwd`.
    pub fn new(cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(cwd, None, Vec::new(), Vec::new(), window, cx)
    }

    /// Starts a login shell in `cwd` with `env` added to its environment.
    pub fn with_env(
        cwd: PathBuf,
        env: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(cwd, None, env, Vec::new(), window, cx)
    }

    /// Runs `script` through the user's login shell (`$SHELL -l -c script`)
    /// in `cwd`, on a tab named `label`. Restarting runs the script again.
    pub fn script(
        cwd: PathBuf,
        label: impl Into<SharedString>,
        script: &str,
        env: Vec<(String, String)>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::unstarted(cwd, None, env, Vec::new(), cx);
        view.shell_args = vec!["-c".to_owned(), script.to_owned()];
        view.label = Some(label.into());
        view.start(cx);
        view
    }

    /// Starts `program args` instead of a shell (used by the example and tests).
    pub fn with_command(
        cwd: PathBuf,
        program: &str,
        args: &[&str],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let command = (
            program.to_string(),
            args.iter().map(|arg| (*arg).to_string()).collect(),
        );
        Self::build(cwd, Some(command), Vec::new(), Vec::new(), window, cx)
    }

    /// Like [`Self::with_command`], with `env` added to and `env_remove`
    /// removed from the child's environment.
    pub fn with_command_env(
        cwd: PathBuf,
        program: &str,
        args: &[&str],
        env: Vec<(String, String)>,
        env_remove: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let command = (
            program.to_string(),
            args.iter().map(|arg| (*arg).to_string()).collect(),
        );
        Self::build(cwd, Some(command), env, env_remove, window, cx)
    }

    fn build(
        cwd: PathBuf,
        command: Option<(String, Vec<String>)>,
        env: Vec<(String, String)>,
        env_remove: Vec<String>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::unstarted(cwd, command, env, env_remove, cx);
        view.start(cx);
        view
    }

    /// The view with no session yet; [`Self::start`] spawns it.
    fn unstarted(
        cwd: PathBuf,
        command: Option<(String, Vec<String>)>,
        env: Vec<(String, String)>,
        env_remove: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        install_bindings(cx);
        Self {
            cwd,
            command,
            shell_args: Vec::new(),
            label: None,
            env,
            env_remove,
            terminal: None,
            typed: false,
            status: Status::Running,
            screen: Screen::default(),
            title: None,
            scroll_offset: 0,
            scroll_remainder: px(0.),
            grid: None,
            measured_grid: Rc::default(),
            grid_origin: Rc::default(),
            selection: None,
            selecting: false,
            all_selected: false,
            auto_open_urls: false,
            pressed_link: None,
            link_opener: None,
            last_auto_opened_url: None,
            _url_open_task: Task::ready(()),
            find: None,
            to_chat: false,
            focus_handle: cx.focus_handle(),
            pane: cx.focus_handle(),
            _events: Task::ready(()),
        }
    }

    /// Where a clicked link goes; without one it opens in the default browser.
    pub(crate) fn set_link_opener(&mut self, open: LinkOpener) {
        self.link_opener = Some(open);
    }

    /// Enables or disables automatically opening newly printed sign-in URLs
    /// in the system browser (used by the Interactive Auth Terminal).
    pub fn set_auto_open_urls(&mut self, enabled: bool) {
        self.auto_open_urls = enabled;
    }

    /// The tab name given at creation, if any.
    pub fn label(&self) -> Option<SharedString> {
        self.label.clone()
    }

    /// Sends Ctrl-C to the foreground program, which stops a dev server and
    /// its children the way pressing it in a terminal does.
    pub fn interrupt(&self) {
        self.send_text("\x03");
    }

    /// Stops this terminal's own child through the PTY's normal termination path.
    pub fn terminate(&self) {
        if let Some(terminal) = &self.terminal {
            terminal.kill();
        }
    }

    /// The handle that receives keyboard input.
    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    /// Contains the focus while anything of this terminal has it.
    pub fn pane(&self) -> &FocusHandle {
        &self.pane
    }

    /// Writes `text` to the PTY as if typed, for example to run a command
    /// (end it with a newline).
    pub fn send_text(&self, text: &str) {
        if let Some(terminal) = &self.terminal
            && let Err(err) = terminal.write_str(text)
        {
            log::debug!("terminal write failed: {err}");
        }
    }

    /// The last `max_lines` lines of output, scrollback included, as plain
    /// text. Empty before the shell starts.
    pub fn recent_text(&self, max_lines: usize) -> String {
        self.terminal
            .as_ref()
            .map(|terminal| terminal.recent_text(max_lines))
            .unwrap_or_default()
    }

    /// The window title the application running in the terminal has set.
    pub fn title(&self) -> Option<SharedString> {
        self.title.clone()
    }

    /// The visible screen as plain text, without trailing blank lines; empty
    /// before the session starts.
    pub fn screen_text(&self) -> String {
        self.terminal
            .as_ref()
            .map(Terminal::text_contents)
            .unwrap_or_default()
    }

    /// Returns the active selection with soft-wrapped lines unwrapped, or the
    /// visible screen text when nothing is selected.
    pub fn copy_text(&self) -> String {
        if self.all_selected {
            return self
                .terminal
                .as_ref()
                .map(Terminal::all_text)
                .unwrap_or_default();
        }
        if let Some(sel) = self.selection {
            let selected = extract_selection(&self.screen.rows, sel);
            if !selected.is_empty() {
                return selected;
            }
        }
        visible_text(&self.screen.rows)
    }

    pub(crate) fn offer_add_to_chat(&mut self) {
        self.to_chat = true;
    }

    /// What is selected, with its line numbers.
    fn selected_lines(&self) -> Option<TerminalSelection> {
        if self.all_selected {
            let text = self.terminal.as_ref()?.all_text();
            let last = text.split('\n').count().saturating_sub(1);
            return numbered_selection(&text, 0, 0, last);
        }
        let selection = self.selection?;
        let (start, end) = selection.ordered();
        numbered_selection(
            &extract_selection(&self.screen.rows, selection),
            self.screen
                .total_scrollback
                .saturating_sub(self.scroll_offset),
            start.row,
            end.row,
        )
    }

    /// Hands the selection to the chat. False when there is nothing selected.
    pub(crate) fn add_to_chat(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(selection) = self.selected_lines().filter(|_| self.to_chat) else {
            return false;
        };
        cx.emit(AddToChat(selection));
        true
    }

    pub(crate) fn deselect(&mut self, cx: &mut Context<Self>) {
        self.clear_selection();
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn select_everything(&mut self, cx: &mut Context<Self>) {
        self.select_all(cx);
    }

    #[cfg(test)]
    pub(crate) fn has_selection(&self) -> bool {
        self.all_selected || self.selection.is_some()
    }

    /// Returns the last valid `http://` or `https://` URL on the visible
    /// screen, joining soft-wrapped lines before matching.
    pub fn detected_url(&self) -> Option<String> {
        detect_last_url(&self.screen.rows)
    }

    /// Whether the child process is still running.
    pub fn is_alive(&self) -> bool {
        matches!(self.status, Status::Running)
            && self.terminal.as_ref().is_some_and(Terminal::is_alive)
    }

    /// The process number of the running child.
    pub fn process_id(&self) -> Option<u32> {
        self.terminal
            .as_ref()
            .filter(|terminal| terminal.is_alive())
            .and_then(Terminal::pid)
    }

    /// Whether the shell works on something: its script, or a program the user
    /// started. A `command` counts as the user's own choice of shell.
    pub fn is_busy(&self) -> bool {
        let script = !self.shell_args.is_empty();
        self.is_alive() && (script || self.terminal.as_ref().is_some_and(Terminal::runs_program))
    }

    /// Whether the shell still waits for its very first command. Later nobody
    /// can tell an empty prompt from a half-typed line, an open quote or a
    /// program that is about to start.
    pub fn is_fresh(&self) -> bool {
        self.is_alive() && !self.typed && !self.is_busy()
    }

    /// Types `command` and Enter.
    pub fn run_line(&mut self, command: &str) {
        self.write_bytes(format!("{command}\n").as_bytes());
    }

    /// Why the child process could not be started; no exit event follows.
    pub fn start_error(&self) -> Option<&SharedString> {
        match &self.status {
            Status::Failed(reason) => Some(reason),
            _ => None,
        }
    }

    /// Ends the current session, if any, and starts a new one with the same
    /// command in the same directory.
    pub fn restart(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.start(cx);
        cx.notify();
    }

    /// Same as [`Self::restart`] for callers without a window handle, such as buttons in
    /// another view.
    pub fn restart_shell(&mut self, cx: &mut Context<Self>) {
        self.start(cx);
        cx.notify();
    }

    /// Clears the visible screen by sending form feed (Ctrl-L), which shells answer with a
    /// redraw at the top. The view jumps back to the live output.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.send_text("\x0c");
        self.scroll_to_bottom();
        cx.notify();
    }

    /// Spawns the session and the task that listens to its events.
    fn start(&mut self, cx: &mut Context<Self>) {
        self.clear_selection();
        self.find = None;
        // Dropping the previous session kills its child and ends its task.
        self.terminal = None;
        self.typed = false;
        self._events = Task::ready(());
        self.status = Status::Running;
        self.screen = Screen::default();
        self.title = None;
        self.scroll_offset = 0;
        self.scroll_remainder = px(0.);
        self.last_auto_opened_url = None;
        self._url_open_task = Task::ready(());

        let mut config = TerminalConfig {
            cwd: self.cwd.clone(),
            env: self.env.clone(),
            env_remove: self.env_remove.clone(),
            ..TerminalConfig::default()
        };
        if let Some((program, args)) = &self.command {
            config.program = Some(program.clone());
            config.args = args.clone();
        } else {
            config.args = self.shell_args.clone();
        }
        if let Some((rows, cols)) = self.grid {
            config.rows = rows;
            config.cols = cols;
        }

        match Terminal::spawn(config) {
            Ok((terminal, events)) => {
                self.terminal = Some(terminal);
                self._events = Self::listen(events, cx);
                self.refresh();
            }
            Err(err) => {
                log::error!("failed to start the terminal: {err:#}");
                self.status = Status::Failed(format!("{err:#}").into());
            }
        }
    }

    fn listen(events: async_channel::Receiver<TerminalEvent>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this
                    .update(cx, |this, cx| this.handle_event(event, cx))
                    .is_err()
                {
                    break;
                }
                // Output without a pause keeps an event ready at all times: keys
                // and frames get their turn between two of them.
                yield_now().await;
            }
        })
    }

    fn handle_event(&mut self, event: TerminalEvent, cx: &mut Context<Self>) {
        match event {
            TerminalEvent::Wakeup => {
                self.refresh();
                if self.auto_open_urls {
                    self.maybe_schedule_auto_open_url(cx);
                }
            }
            TerminalEvent::Title(title) => {
                self.title = (!title.is_empty()).then(|| title.into());
            }
            TerminalEvent::Bell => return,
            TerminalEvent::Exited { code } => {
                self.status = Status::Exited(code);
                self.refresh();
                cx.emit(TerminalExited(code));
            }
        }
        cx.notify();
    }

    /// Debounces auto-opening a detected sign-in URL so long wrapped URLs
    /// finish streaming before the browser opens.
    fn maybe_schedule_auto_open_url(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.detected_url() else {
            return;
        };
        if self.last_auto_opened_url.as_deref() == Some(url.as_str()) {
            return;
        }
        if !should_auto_open_url(&visible_text(&self.screen.rows), &url) {
            return;
        }
        self._url_open_task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.auto_open_urls {
                    return;
                }
                let Some(final_url) = this.detected_url() else {
                    return;
                };
                if this.last_auto_opened_url.as_deref() == Some(final_url.as_str()) {
                    return;
                }
                if !should_auto_open_url(&visible_text(&this.screen.rows), &final_url) {
                    return;
                }
                this.last_auto_opened_url = Some(final_url.clone());
                cx.open_url(&final_url);
            });
        });
    }

    /// Copies the screen from the terminal. Calling the backend's `snapshot`
    /// is also what re-arms its wakeups.
    fn refresh(&mut self) {
        let Some(terminal) = &self.terminal else {
            return;
        };
        let mut screen = terminal.snapshot(self.scroll_offset);
        if self.scroll_offset > 0 {
            // Keep the same history on screen while new output pushes lines
            // into the scrollback.
            let grown = screen
                .total_scrollback
                .saturating_sub(self.screen.total_scrollback);
            if grown > 0 {
                self.scroll_offset += grown;
                screen = terminal.snapshot(self.scroll_offset);
            }
        }
        self.scroll_offset = self.scroll_offset.min(screen.total_scrollback);
        self.screen = screen;
    }

    /// Applies a measured grid size to the terminal when it differs from the
    /// one in use.
    fn apply_grid(&mut self, rows: u16, cols: u16, cx: &mut Context<Self>) {
        if self.grid == Some((rows, cols)) {
            return;
        }
        self.clear_selection();
        self.grid = Some((rows, cols));
        if let Some(terminal) = &self.terminal {
            if let Err(err) = terminal.resize(rows, cols) {
                log::warn!("terminal resize failed: {err:#}");
            }
            self.refresh();
        }
        cx.notify();
    }

    fn scroll_to_bottom(&mut self) {
        if self.scroll_offset != 0 {
            self.scroll_offset = 0;
            self.scroll_remainder = px(0.);
            self.refresh();
        }
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        self.typed = true;
        if let Some(terminal) = &self.terminal
            && let Err(err) = terminal.write(bytes)
        {
            log::debug!("terminal write failed: {err}");
        }
    }

    /// Encodes a key press for the terminal and sends it.
    fn send_key(&mut self, key: &str, modifiers: KeyModifiers, cx: &mut Context<Self>) {
        let Some(terminal) = &self.terminal else {
            return;
        };
        if let Some(bytes) = encode_key(key, modifiers, terminal.app_cursor_mode()) {
            self.scroll_to_bottom();
            self.write_bytes(&bytes);
            cx.notify();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        // Command shortcuts belong to the application (copy and paste are
        // bound as actions).
        if keystroke.modifiers.platform {
            return;
        }
        if !matches!(self.status, Status::Running) {
            if keystroke.key == "enter" {
                self.restart(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        let Some(terminal) = &self.terminal else {
            return;
        };
        if let Some(bytes) = key_bytes(keystroke, terminal.app_cursor_mode()) {
            self.clear_selection();
            self.scroll_to_bottom();
            self.write_bytes(&bytes);
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn clear_selection(&mut self) {
        self.selection = None;
        self.selecting = false;
        self.all_selected = false;
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.clear_selection();
        self.all_selected = true;
        cx.notify();
    }

    /// Moves the view `lines` into history (negative towards the latest
    /// output). Returns whether it moved.
    fn scroll_by(&mut self, lines: isize, cx: &mut Context<Self>) -> bool {
        let offset = self
            .scroll_offset
            .saturating_add_signed(lines)
            .min(self.screen.total_scrollback);
        if offset == self.scroll_offset {
            return false;
        }
        // A grid selection is relative to what is on screen.
        self.selection = None;
        self.selecting = false;
        self.scroll_offset = offset;
        self.refresh();
        cx.notify();
        true
    }

    /// A history shortcut. A full-screen program has no history to show, so it
    /// gets the key instead.
    fn scroll_history(&mut self, lines: isize, cx: &mut Context<Self>) {
        if self
            .terminal
            .as_ref()
            .is_some_and(Terminal::alternate_screen)
        {
            // On to `on_key_down`, which sends it to the program.
            cx.propagate();
        } else {
            self.scroll_by(lines, cx);
        }
    }

    /// One screenful, keeping a line of context.
    fn page(&self) -> isize {
        self.screen.rows.len().saturating_sub(1).max(1) as isize
    }

    fn grid_point(&self, pos: Point<Pixels>, window: &Window, cx: &App) -> Option<GridPoint> {
        let last_row = self.screen.rows.len().checked_sub(1)?;
        let metrics = CellMetrics::measure(window, cx);
        let origin = self.grid_origin.get();
        let rel_x = (pos.x - origin.x).max(px(0.));
        let rel_y = (pos.y - origin.y).max(px(0.));
        let row = ((rel_y / metrics.height).floor() as usize).min(last_row);
        let col = ((rel_x / metrics.width).floor() as usize).min(usize::from(self.screen.cols));
        Some(GridPoint { row, col })
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.all_selected = false;
        let Some(pt) = self.grid_point(event.position, window, cx) else {
            return;
        };

        // macOS treats Ctrl+click as a secondary click, so it never follows a link.
        let secondary = cfg!(target_os = "macos") && event.modifiers.control;
        self.pressed_link = url_at(&self.screen.rows, pt)
            .filter(|_| event.click_count == 1 && !event.modifiers.shift && !secondary);

        if event.click_count == 2 {
            self.selection = select_token_at(&self.screen.rows, pt);
            self.selecting = false;
        } else if event.click_count >= 3 {
            self.selection = select_logical_line(&self.screen.rows, pt.row);
            self.selecting = false;
        } else {
            self.selection = Some(Selection {
                anchor: pt,
                head: pt,
            });
            self.selecting = true;
        }
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.selecting {
            return;
        }
        let Some(pt) = self.grid_point(event.position, window, cx) else {
            return;
        };
        if let Some(sel) = &mut self.selection {
            sel.head = pt;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selecting {
            return;
        }
        self.selecting = false;
        if self.selection.is_some_and(|sel| sel.anchor == sel.head) {
            self.selection = None;
        }
        cx.notify();
        // A drag selects text; only a click that stays on the link follows it.
        let Some(url) = self.pressed_link.take() else {
            return;
        };
        if self.selection.is_some()
            || self
                .grid_point(event.position, window, cx)
                .and_then(|pt| url_at(&self.screen.rows, pt))
                != Some(url.clone())
        {
            return;
        }
        match self.link_opener.clone() {
            Some(open) => {
                let default_browser = event.modifiers.platform || event.modifiers.control;
                // Deferred: the opener updates the workspace, which may read this view.
                window.defer(cx, move |window, cx| {
                    open(&url, default_browser, window, cx)
                });
            }
            None => cx.open_url(&url),
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let line_height = CellMetrics::measure(window, cx).height;
        self.scroll_remainder += event.delta.pixel_delta(line_height).y;
        // Moving the content down reveals older output.
        let lines = (self.scroll_remainder / line_height).trunc();
        if lines != 0. {
            self.scroll_remainder -= line_height * lines;
            if !self.scroll_by(lines as isize, cx) {
                self.scroll_remainder = px(0.);
            }
        }
        cx.stop_propagation();
    }

    fn copy_screen(&mut self, _: &CopyScreen, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.copy_text();
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &PasteClipboard, _: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        if !matches!(self.status, Status::Running) {
            return;
        }
        self.clear_selection();
        self.scroll_to_bottom();
        self.typed = true;
        if let Some(terminal) = &self.terminal {
            if let Err(err) = terminal.paste(&text) {
                log::debug!("terminal paste failed: {err}");
            }
            cx.notify();
        }
    }

    /// T3 Code's terminal menu.
    fn menu_entries(&self, owner: &WeakEntity<Self>) -> Vec<Entry> {
        let selected = self.all_selected
            || self
                .selection
                .is_some_and(|sel| !extract_selection(&self.screen.rows, sel).is_empty());
        let act = |label: &'static str, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let owner = owner.clone();
            Entry::new(label).run(move |window, cx| {
                let _ = owner.update(cx, |this, cx| run(this, window, cx));
            })
        };
        // Output keeps moving under an open menu, so what was selected when it opened
        // must still be what is selected when the row is pressed.
        let seen = selected.then(|| self.copy_text());
        let add = self.to_chat.then(|| {
            let owner = owner.clone();
            Entry::new("Add to chat")
                .run(move |_, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        if Some(this.copy_text()) == seen {
                            this.add_to_chat(cx);
                        }
                    });
                })
                .disabled(!selected)
        });
        let rows = [
            act("Copy", |this, window, cx| {
                this.copy_screen(&CopyScreen, window, cx)
            })
            .disabled(!selected),
            act("Paste", |this, window, cx| {
                this.paste(&PasteClipboard, window, cx)
            })
            .disabled(!matches!(self.status, Status::Running)),
            act("Select all", |this, _, cx| this.select_all(cx)),
            act("Jump to latest", |this, _, cx| {
                this.scroll_to_bottom();
                cx.notify();
            }),
        ];
        add.into_iter().chain(rows).collect()
    }

    /// The line shown over the bottom of the view when there is no live child.
    fn notice(&self) -> Option<SharedString> {
        match &self.status {
            Status::Running => None,
            Status::Exited(Some(code)) => {
                Some(format!("Process exited (code {code}). Press Enter to restart.").into())
            }
            Status::Exited(None) => {
                Some("Process terminated by a signal. Press Enter to restart.".into())
            }
            Status::Failed(reason) => Some(
                format!("Could not start the terminal: {reason}. Press Enter to retry.").into(),
            ),
        }
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The terminal bytes for a key press, or `None` when it is not terminal
/// input.
///
/// Printable keys send the text the platform produced for them, so layouts
/// and shifted symbols work. Control combinations, Alt as a meta key (when it
/// did not compose a different character) and named keys go through
/// [`encode_key`].
fn key_bytes(keystroke: &Keystroke, app_cursor_mode: bool) -> Option<Vec<u8>> {
    let modifiers = KeyModifiers {
        ctrl: keystroke.modifiers.control,
        alt: keystroke.modifiers.alt,
        shift: keystroke.modifiers.shift,
        cmd: keystroke.modifiers.platform,
    };
    let named = keystroke.key.chars().count() > 1;
    if !named
        && !modifiers.ctrl
        && let Some(text) = keystroke
            .key_char
            .as_deref()
            .filter(|text| !text.is_empty())
        && !(modifiers.alt && text.eq_ignore_ascii_case(&keystroke.key))
    {
        return Some(text.as_bytes().to_vec());
    }
    if !named && modifiers.shift {
        return encode_key(&keystroke.key.to_uppercase(), modifiers, app_cursor_mode);
    }
    encode_key(&keystroke.key, modifiers, app_cursor_mode)
}

/// The text of the given rows without trailing spaces or empty lines,
/// joining soft-wrapped rows without inserting newlines.
fn visible_text(rows: &[Row]) -> String {
    let end = rows
        .iter()
        .rposition(|row| {
            let text = row.text();
            if row.wrapped {
                !text.is_empty()
            } else {
                !text.trim_end().is_empty()
            }
        })
        .map_or(0, |last| last + 1);
    if end == 0 {
        return String::new();
    }
    let mut out = String::new();
    for (idx, row) in rows[..end].iter().enumerate() {
        let text = row.text();
        out.push_str(if row.wrapped { &text } else { text.trim_end() });
        if idx + 1 < end && !row.wrapped {
            out.push('\n');
        }
    }
    out
}

/// Extracts the selected characters across `rows`, joining soft-wrapped rows
/// without inserting newlines and trimming trailing spaces on non-wrapped rows.
fn extract_selection(rows: &[Row], sel: Selection) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let (start, end) = sel.ordered();
    if start == end || start.row >= rows.len() {
        return String::new();
    }
    let last_row = end.row.min(rows.len() - 1);
    let mut out = String::new();
    for (r, row) in rows.iter().enumerate().take(last_row + 1).skip(start.row) {
        let row_text = row.text();
        let char_len = row_text.chars().count();
        let s0 = if r == start.row {
            start.col.min(char_len)
        } else {
            0
        };
        let s1 = if r == end.row {
            end.col.min(char_len)
        } else {
            char_len
        };
        let slice = if s0 < s1 {
            let (_, rest) = split_chars(&row_text, s0);
            let (mid, _) = split_chars(rest, s1 - s0);
            if row.wrapped { mid } else { mid.trim_end() }
        } else {
            ""
        };
        out.push_str(slice);
        if r < last_row && !row.wrapped {
            out.push('\n');
        }
    }
    out
}

/// Returns `(first_row, last_row, text)` for the logical unwrapped line
/// containing `row_idx`.
fn logical_line(rows: &[Row], row_idx: usize) -> (usize, usize, String) {
    let mut first = row_idx;
    while first > 0 && rows[first - 1].wrapped {
        first -= 1;
    }
    let mut last = row_idx;
    while last + 1 < rows.len() && rows[last].wrapped {
        last += 1;
    }
    let mut text = String::new();
    for row in &rows[first..=last] {
        text.push_str(&row.text());
    }
    (first, last, text)
}

fn grid_to_char_idx(rows: &[Row], first: usize, pt: GridPoint) -> Option<usize> {
    let row_len = rows.get(pt.row)?.text().chars().count();
    if pt.col >= row_len {
        return None;
    }
    let offset: usize = rows[first..pt.row]
        .iter()
        .map(|row| row.text().chars().count())
        .sum();
    Some(offset + pt.col)
}

fn char_idx_to_grid(
    rows: &[Row],
    first: usize,
    last: usize,
    mut char_idx: usize,
    inclusive_end: bool,
) -> GridPoint {
    for (r, row) in rows.iter().enumerate().take(last + 1).skip(first) {
        let len = row.text().chars().count();
        if char_idx < len
            || (inclusive_end && char_idx == len && (char_idx > 0 || r == first))
            || r == last
        {
            return GridPoint {
                row: r,
                col: char_idx.min(len),
            };
        }
        char_idx -= len;
    }
    GridPoint { row: last, col: 0 }
}

/// Finds all `http://` and `https://` URLs in `line`, returning
/// `(char_start, char_end, url)` with trailing punctuation stripped.
fn find_urls(line: &str) -> Vec<(usize, usize, &str)> {
    const TRAILING_PUNCT: &[char] = &['.', ',', ';', ':', ')', '\'', '"', ']', '>'];
    let mut urls = Vec::new();
    let mut search_from = 0;
    while search_from < line.len() {
        let rest = &line[search_from..];
        let next = [rest.find("https://"), rest.find("http://")]
            .into_iter()
            .flatten()
            .min();
        let Some(rel_start) = next else {
            break;
        };
        let byte_start = search_from + rel_start;
        let scheme_len = if line[byte_start..].starts_with("https://") {
            "https://".len()
        } else {
            "http://".len()
        };
        let after = &line[byte_start..];
        let raw_len = after
            .find(|c: char| c.is_whitespace() || c.is_control())
            .unwrap_or(after.len());
        let raw = &after[..raw_len];
        let trimmed = raw.trim_end_matches(TRAILING_PUNCT);
        if trimmed.len() > scheme_len {
            let char_start = line[..byte_start].chars().count();
            let char_end = char_start + trimmed.chars().count();
            urls.push((char_start, char_end, trimmed));
        }
        search_from = byte_start + raw_len.max(scheme_len);
    }
    urls
}

fn detect_last_url(rows: &[Row]) -> Option<String> {
    let mut idx = 0;
    let mut last = None;
    while idx < rows.len() {
        let (_, end, text) = logical_line(rows, idx);
        for (_, _, url) in find_urls(&text) {
            last = Some(url.to_string());
        }
        idx = end + 1;
    }
    last
}

/// Whether `url` printed in an auth terminal should be opened automatically in
/// the system browser. Skips local callback URLs and CLIs that already report
/// having opened the browser themselves.
fn should_auto_open_url(screen_text: &str, url: &str) -> bool {
    let lower_url = url.to_ascii_lowercase();
    let after_scheme = lower_url
        .strip_prefix("https://")
        .or_else(|| lower_url.strip_prefix("http://"))
        .unwrap_or("");
    let host = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let is_local = host == "localhost"
        || host.starts_with("localhost:")
        || host == "127.0.0.1"
        || host.starts_with("127.0.0.1:")
        || host == "[::1]"
        || host.starts_with("[::1]:");
    if is_local || host.is_empty() {
        return false;
    }
    let lower_screen = screen_text.to_ascii_lowercase();
    const CLI_ALREADY_OPENED: [&str; 5] = [
        "if the browser didn't open",
        "if your browser didn't open",
        "if it doesn't open",
        "opening in your browser",
        "opened in your browser",
    ];
    !CLI_ALREADY_OPENED
        .iter()
        .any(|phrase| lower_screen.contains(phrase))
}

/// Returns the `http://` or `https://` URL covering `pt` on its logical
/// unwrapped line, if any.
fn url_at(rows: &[Row], pt: GridPoint) -> Option<String> {
    if pt.row >= rows.len() {
        return None;
    }
    let (first, _, text) = logical_line(rows, pt.row);
    let cursor_char = grid_to_char_idx(rows, first, pt)?;
    find_urls(&text)
        .into_iter()
        .find(|(start, end, _)| (*start..*end).contains(&cursor_char))
        .map(|(_, _, url)| url.to_string())
}

fn select_token_at(rows: &[Row], pt: GridPoint) -> Option<Selection> {
    if pt.row >= rows.len() {
        return None;
    }
    let (first, last, text) = logical_line(rows, pt.row);
    let cursor_char = grid_to_char_idx(rows, first, pt)?;
    let chars: Vec<char> = text.chars().collect();
    if chars.get(cursor_char).is_none_or(|c| c.is_whitespace()) {
        return None;
    }
    let mut start = cursor_char;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let mut end = cursor_char + 1;
    while end < chars.len() && !chars[end].is_whitespace() {
        end += 1;
    }
    Some(Selection {
        anchor: char_idx_to_grid(rows, first, last, start, false),
        head: char_idx_to_grid(rows, first, last, end, true),
    })
}

fn select_logical_line(rows: &[Row], row_idx: usize) -> Option<Selection> {
    if row_idx >= rows.len() {
        return None;
    }
    let (first, last, _) = logical_line(rows, row_idx);
    let last_len = rows[last].text().trim_end_matches(' ').chars().count();
    let anchor = GridPoint { row: first, col: 0 };
    let head = GridPoint {
        row: last,
        col: last_len,
    };
    (anchor < head).then_some(Selection { anchor, head })
}

fn row_selected_cols(sel: Option<(GridPoint, GridPoint)>, row: usize) -> Option<(usize, usize)> {
    let (start, end) = sel?;
    if row < start.row || row > end.row || start == end {
        return None;
    }
    let s0 = if row == start.row { start.col } else { 0 };
    let s1 = if row == end.row { end.col } else { usize::MAX };
    (s0 < s1).then_some((s0, s1))
}

/// Font and cell size of the terminal grid.
#[derive(Clone)]
struct CellMetrics {
    font: Font,
    font_size: Pixels,
    width: Pixels,
    height: Pixels,
}

impl CellMetrics {
    /// Measures the theme's monospace font: the advance of one glyph and the
    /// line height.
    fn measure(window: &Window, cx: &App) -> Self {
        let font = crate::broadcast::uncovered(font(crate::theme::terminal_font(cx)));
        let font_size = crate::theme::terminal_font_size(cx);
        let text_system = window.text_system();
        let font_id = text_system.resolve_font(&font);
        let width = text_system
            .advance(font_id, font_size, 'm')
            .map_or(font_size * 0.6, |advance| advance.width);
        let natural =
            text_system.ascent(font_id, font_size) + text_system.descent(font_id, font_size).abs();
        let height = (natural * LINE_SPACING).ceil();
        Self {
            font,
            font_size,
            width,
            height: if height > font_size {
                height
            } else {
                font_size
            },
        }
    }

    /// How many whole rows and columns fit in `size`, or `None` while the
    /// area is still empty.
    fn grid_for(&self, size: Size<Pixels>) -> Option<(u16, u16)> {
        if size.width < self.width || size.height < self.height {
            return None;
        }
        let rows = (size.height / self.height).floor().min(f32::from(u16::MAX));
        let cols = (size.width / self.width).floor().min(f32::from(u16::MAX));
        Some((rows as u16, cols as u16))
    }
}

/// Theme colours resolved for drawing terminal cells.
struct Colors {
    foreground: Hsla,
    background: Hsla,
    cursor: Hsla,
    ansi: [Hsla; 16],
}

impl Colors {
    fn new(palette: &Palette, cx: &App) -> Self {
        let theme = cx.theme();
        let dark = theme.is_dark();
        Self {
            foreground: palette.terminal_foreground,
            background: palette.terminal,
            cursor: palette.terminal_cursor,
            ansi: [
                if dark {
                    palette.text_faint
                } else {
                    theme.foreground
                },
                theme.red,
                theme.green,
                theme.yellow,
                theme.blue,
                theme.magenta,
                theme.cyan,
                palette.text_secondary,
                theme.muted_foreground,
                theme.red_light,
                theme.green_light,
                theme.yellow_light,
                theme.blue_light,
                theme.magenta_light,
                theme.cyan_light,
                theme.foreground,
            ],
        }
    }

    /// The colour of a terminal colour, or `None` for the default.
    fn resolve(&self, color: TermColor) -> Option<Hsla> {
        match color {
            TermColor::Default => None,
            TermColor::Indexed(index) if index < 16 => Some(self.ansi[usize::from(index)]),
            TermColor::Indexed(index) => {
                let (r, g, b) = ansi_palette(index);
                Some(rgb_color(r, g, b))
            }
            TermColor::Rgb(r, g, b) => Some(rgb_color(r, g, b)),
        }
    }

    /// The text run for `len` bytes drawn in `style`; `cursor` draws the
    /// block cursor's inverse colours instead.
    fn text_run(
        &self,
        len: usize,
        style: &StyledRun,
        cursor: bool,
        selection_bg: Option<Hsla>,
        metrics: &CellMetrics,
    ) -> TextRun {
        let mut fg = self.resolve(style.fg);
        let mut bg = self.resolve(style.bg);
        if style.inverse {
            let swapped_fg = bg.unwrap_or(self.background);
            let swapped_bg = fg.unwrap_or(self.foreground);
            fg = Some(swapped_fg);
            bg = Some(swapped_bg);
        }
        let mut color = fg.unwrap_or(self.foreground);
        if cursor {
            color = self.background;
            bg = Some(self.cursor);
        } else {
            if style.dim {
                color = color.opacity(DIM_OPACITY);
            }
            if let Some(sel_bg) = selection_bg {
                bg = Some(sel_bg);
            }
        }
        TextRun {
            len,
            font: Font {
                weight: if style.bold {
                    FontWeight::BOLD
                } else {
                    FontWeight::NORMAL
                },
                style: if style.italic {
                    FontStyle::Italic
                } else {
                    FontStyle::Normal
                },
                ..metrics.font.clone()
            },
            color,
            background_color: bg,
            underline: style.underline.then_some(UnderlineStyle {
                thickness: px(1.),
                color: Some(color),
                wavy: false,
            }),
            strikethrough: None,
        }
    }
}

fn rgb_color(r: u8, g: u8, b: u8) -> Hsla {
    rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)).into()
}

/// Splits `text` after `chars` characters.
fn split_chars(text: &str, chars: usize) -> (&str, &str) {
    let at = text
        .char_indices()
        .nth(chars)
        .map_or(text.len(), |(index, _)| index);
    text.split_at(at)
}

/// `runs` with the colour and background of each of `marks`, byte ranges in
/// order, painted over it.
fn mark_runs(
    runs: Vec<TextRun>,
    marks: &[(std::ops::Range<usize>, Option<Hsla>, Hsla)],
) -> Vec<TextRun> {
    let mut marked = Vec::with_capacity(runs.len() + marks.len() * 2);
    let mut start = 0;
    for run in runs {
        let end = start + run.len;
        let mut at = start;
        for (range, color, background) in marks {
            let (from, to) = (range.start.max(at), range.end.min(end));
            if from >= to {
                continue;
            }
            if from > at {
                marked.push(TextRun {
                    len: from - at,
                    ..run.clone()
                });
            }
            marked.push(TextRun {
                len: to - from,
                color: color.unwrap_or(run.color),
                background_color: Some(*background),
                ..run.clone()
            });
            at = to;
        }
        if end > at {
            marked.push(TextRun {
                len: end - at,
                ..run
            });
        }
        start = end;
    }
    marked
}

/// Builds the text and runs of one row, drawing the block cursor at column
/// `cursor` and highlighting `selected_cols` (inclusive start, exclusive end).
/// Columns are counted in characters.
fn row_text(
    row: &Row,
    cursor: Option<usize>,
    selected_cols: Option<(usize, usize)>,
    selection_bg: Hsla,
    colors: &Colors,
    metrics: &CellMetrics,
) -> (String, Vec<TextRun>) {
    let mut text = String::new();
    let mut runs = Vec::new();
    let mut push = |segment: &str, style: &StyledRun, is_cursor: bool, sel_bg: Option<Hsla>| {
        if !segment.is_empty() {
            text.push_str(segment);
            runs.push(colors.text_run(segment.len(), style, is_cursor, sel_bg, metrics));
        }
    };

    let mut col = 0;
    for run in &row.runs {
        let width = run.text.chars().count();
        let mut splits = vec![0, width];
        if let Some(at) = cursor {
            for edge in [at, at + 1] {
                if edge > col && edge < col + width {
                    splits.push(edge - col);
                }
            }
        }
        if let Some((s0, s1)) = selected_cols {
            for edge in [s0, s1] {
                if edge > col && edge < col + width {
                    splits.push(edge - col);
                }
            }
        }
        splits.sort_unstable();
        splits.dedup();

        let mut remaining = run.text.as_str();
        let mut prev = 0;
        for next in splits.into_iter().skip(1) {
            let (segment, rest) = split_chars(remaining, next - prev);
            remaining = rest;
            let abs_start = col + prev;
            let abs_end = col + next;
            let is_cursor = cursor == Some(abs_start);
            let is_selected = !is_cursor
                && selected_cols.is_some_and(|(s0, s1)| abs_start >= s0 && abs_end <= s1);
            push(segment, run, is_cursor, is_selected.then_some(selection_bg));
            prev = next;
        }
        col += width;
    }
    if let Some(at) = cursor
        && at >= col
    {
        // The cursor is past the end of the trimmed row.
        let plain = StyledRun::default();
        push(&" ".repeat(at - col), &plain, false, None);
        push(" ", &plain, true, None);
    }
    (text, runs)
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = CellMetrics::measure(window, cx);
        let palette = palette(cx);
        let colors = Colors::new(&palette, cx);
        let focused = self.focus_handle.is_focused(window);
        let running = matches!(self.status, Status::Running);
        let cursor = self.screen.cursor.filter(|_| running);
        let ordered_selection = if self.all_selected {
            Some((
                GridPoint { row: 0, col: 0 },
                GridPoint {
                    row: self.screen.rows.len(),
                    col: 0,
                },
            ))
        } else {
            self.selection.map(|sel| sel.ordered())
        };
        let selection_bg = palette.terminal_selection;

        let rows: Vec<Div> = self
            .screen
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let cursor_col = cursor
                    .filter(|&(cursor_row, _)| focused && usize::from(cursor_row) == index)
                    .map(|(_, col)| usize::from(col));
                let selected_cols = row_selected_cols(ordered_selection, index);
                let line = div()
                    .w_full()
                    .h(metrics.height)
                    .flex_none()
                    .overflow_hidden();
                let (text, mut runs) = row_text(
                    row,
                    cursor_col,
                    selected_cols,
                    selection_bg,
                    &colors,
                    &metrics,
                );
                let found = self.found_in(index, &text, &palette);
                if !found.is_empty() {
                    runs = mark_runs(runs, &found);
                }
                if text.is_empty() {
                    line
                } else {
                    line.child(StyledText::new(text).with_runs(runs))
                }
            })
            .collect();

        // Reports the measured size back to the view after the frame, so the
        // terminal is resized only when the grid changes.
        let measured_grid = self.measured_grid.clone();
        let grid_origin = self.grid_origin.clone();
        let view = cx.weak_entity();
        let cell = metrics.clone();
        let measure = canvas(
            move |bounds, _, cx| {
                grid_origin.set(bounds.origin);
                let Some(grid) = cell.grid_for(bounds.size) else {
                    return;
                };
                if measured_grid.replace(Some(grid)) == Some(grid) {
                    return;
                }
                cx.defer(move |cx| {
                    view.update(cx, |this, cx| this.apply_grid(grid.0, grid.1, cx))
                        .ok();
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        // Without focus the cursor is an outline, drawn over the cell.
        let outline = (!focused)
            .then_some(cursor)
            .flatten()
            .map(|(cursor_row, cursor_col)| {
                div()
                    .absolute()
                    .left(metrics.width * f32::from(cursor_col))
                    .top(metrics.height * f32::from(cursor_row))
                    .w(metrics.width)
                    .h(metrics.height)
                    .border_1()
                    .border_color(colors.foreground)
            });

        let notice = self.notice().map(|message| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(metrics.height)
                .px(px(GRID_INSET))
                .overflow_hidden()
                .whitespace_nowrap()
                .bg(palette.surface)
                .text_color(cx.theme().muted_foreground)
                .child(message)
        });

        let terminal =
            div()
                .id(("perihelion-terminal", cx.entity_id()))
                .key_context(KEY_CONTEXT)
                .track_focus(&self.focus_handle)
                .on_key_down(cx.listener(Self::on_key_down))
                .on_scroll(cx.listener(Self::on_scroll))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                .on_mouse_move(cx.listener(Self::on_mouse_move))
                .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
                .cursor(CursorStyle::IBeam)
                .on_action(cx.listener(|this, _: &SendTab, _, cx| {
                    this.send_key("tab", KeyModifiers::default(), cx);
                }))
                .on_action(cx.listener(|this, _: &SendBackTab, _, cx| {
                    let modifiers = KeyModifiers {
                        shift: true,
                        ..KeyModifiers::default()
                    };
                    this.send_key("tab", modifiers, cx);
                }))
                .on_action(cx.listener(|this, _: &SendInterrupt, _, cx| {
                    let modifiers = KeyModifiers {
                        ctrl: true,
                        ..KeyModifiers::default()
                    };
                    this.send_key("c", modifiers, cx);
                }))
                .on_action(cx.listener(Self::copy_screen))
                .on_action(cx.listener(|this, _: &edit::SelectAll, _, cx| this.select_all(cx)))
                .on_action(cx.listener(|this, _: &ScrollPageUp, _, cx| {
                    this.scroll_history(this.page(), cx);
                }))
                .on_action(cx.listener(|this, _: &ScrollPageDown, _, cx| {
                    this.scroll_history(-this.page(), cx);
                }))
                .on_action(cx.listener(|this, _: &ScrollToStart, _, cx| {
                    this.scroll_history(isize::MAX, cx);
                }))
                .on_action(cx.listener(|this, _: &ScrollToLatest, _, cx| {
                    this.scroll_history(isize::MIN, cx);
                }))
                .on_action(cx.listener(Self::paste))
                .on_action(cx.listener(|this, _: &find::FindInTerminal, window, cx| {
                    this.open_find(window, cx)
                }))
                .on_action(
                    cx.listener(|this, _: &crate::workspace::PasteInline, window, cx| {
                        this.paste(&PasteClipboard, window, cx)
                    }),
                )
                .size_full()
                .p(px(GRID_INSET))
                .overflow_hidden()
                .bg(palette.terminal)
                .font(metrics.font.clone())
                .text_size(metrics.font_size)
                .line_height(metrics.height)
                .text_color(colors.foreground)
                .child(
                    div()
                        .relative()
                        .size_full()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .whitespace_nowrap()
                        .child(measure)
                        .children(rows)
                        .children(outline)
                        .children(notice),
                );
        div()
            .relative()
            .size_full()
            .track_focus(&self.pane)
            .child(terminal.context_menu({
                let view = cx.entity().downgrade();
                move |menu, window, cx| {
                    let Some(entries) = view.upgrade().map(|it| it.read(cx).menu_entries(&view))
                    else {
                        return menu;
                    };
                    menus::fill(menu, &entries, window, cx)
                }
            }))
            .children(self.render_find(cx))
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: the Kit glob also brings in a `test` macro that would
    // shadow Rust's `#[test]`.
    use super::{
        CellMetrics, GridPoint, Keystroke, Modifiers, Row, Selection, StyledRun, detect_last_url,
        extract_selection, font, key_bytes, px, select_logical_line, select_token_at,
        should_auto_open_url, size, split_chars, url_at, visible_text,
    };

    fn keystroke(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.to_string(),
            key_char: key_char.map(str::to_string),
        }
    }

    fn ctrl() -> Modifiers {
        Modifiers {
            control: true,
            ..Modifiers::default()
        }
    }

    fn alt() -> Modifiers {
        Modifiers {
            alt: true,
            ..Modifiers::default()
        }
    }

    #[test]
    fn printable_keys_send_the_platform_text() {
        let plain = Modifiers::default();
        assert_eq!(
            key_bytes(&keystroke("a", Some("a"), plain), false),
            Some(b"a".to_vec())
        );
        // Shift on a letter: the platform reports the lowercase key and the
        // shifted text.
        let shift = Modifiers {
            shift: true,
            ..plain
        };
        assert_eq!(
            key_bytes(&keystroke("a", Some("A"), shift), false),
            Some(b"A".to_vec())
        );
        assert_eq!(
            key_bytes(&keystroke("e", Some("é"), plain), false),
            Some("é".as_bytes().to_vec())
        );
    }

    #[test]
    fn control_and_named_keys_are_encoded() {
        // The interrupt key must still reach the child.
        assert_eq!(
            key_bytes(&keystroke("c", None, ctrl()), false),
            Some(vec![0x03])
        );
        let plain = Modifiers::default();
        assert_eq!(
            key_bytes(&keystroke("enter", Some("\n"), plain), false),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            key_bytes(&keystroke("up", None, plain), true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(key_bytes(&keystroke("f13", None, plain), false), None);
    }

    #[test]
    fn alt_is_meta_unless_it_composed_a_character() {
        // Where Alt leaves the text unchanged it acts as meta.
        assert_eq!(
            key_bytes(&keystroke("b", Some("b"), alt()), false),
            Some(b"\x1bb".to_vec())
        );
        // Where it composed another character, that character is typed.
        assert_eq!(
            key_bytes(&keystroke("b", Some("\u{222b}"), alt()), false),
            Some("\u{222b}".as_bytes().to_vec())
        );
    }

    #[test]
    fn command_shortcuts_are_not_terminal_input() {
        let cmd = Modifiers {
            platform: true,
            ..Modifiers::default()
        };
        assert_eq!(key_bytes(&keystroke("c", None, cmd), false), None);
    }

    #[test]
    fn visible_text_trims_rows_and_trailing_blank_lines() {
        let row = |text: &str| Row {
            runs: vec![StyledRun {
                text: text.to_string(),
                ..StyledRun::default()
            }],
            wrapped: false,
        };
        let rows = [row("one  "), Row::default(), row("three"), Row::default()];
        assert_eq!(visible_text(&rows), "one\n\nthree");
        assert_eq!(visible_text(&[]), "");
    }

    #[test]
    fn split_chars_counts_characters_not_bytes() {
        assert_eq!(split_chars("a\u{e9}c", 2), ("a\u{e9}", "c"));
        assert_eq!(split_chars("abc", 0), ("", "abc"));
        assert_eq!(split_chars("abc", 9), ("abc", ""));
    }

    #[test]
    fn grid_fits_whole_cells_and_ignores_an_empty_area() {
        let metrics = CellMetrics {
            font: font("Mono"),
            font_size: px(12.),
            width: px(7.),
            height: px(16.),
        };
        assert_eq!(metrics.grid_for(size(px(70.), px(48.))), Some((3, 10)));
        assert_eq!(metrics.grid_for(size(px(76.), px(55.))), Some((3, 10)));
        assert_eq!(metrics.grid_for(size(px(0.), px(0.))), None);
    }

    fn make_row(text: &str, wrapped: bool) -> Row {
        Row {
            runs: vec![StyledRun {
                text: text.to_string(),
                ..StyledRun::default()
            }],
            wrapped,
        }
    }

    #[test]
    fn extract_selection_single_and_multi_line() {
        let rows = [
            make_row("hello world  ", false),
            make_row("second line", false),
            make_row("third", false),
        ];

        // Single-line forward and reversed.
        let sel = Selection {
            anchor: GridPoint { row: 0, col: 6 },
            head: GridPoint { row: 0, col: 11 },
        };
        assert_eq!(extract_selection(&rows, sel), "world");
        let rev = Selection {
            anchor: sel.head,
            head: sel.anchor,
        };
        assert_eq!(extract_selection(&rows, rev), "world");

        // Multi-line across non-wrapped rows trims trailing spaces and joins with '\n'.
        let multi = Selection {
            anchor: GridPoint { row: 0, col: 6 },
            head: GridPoint { row: 2, col: 3 },
        };
        assert_eq!(extract_selection(&rows, multi), "world\nsecond line\nthi");

        // Empty selection returns empty string.
        let empty = Selection {
            anchor: GridPoint { row: 1, col: 2 },
            head: GridPoint { row: 1, col: 2 },
        };
        assert_eq!(extract_selection(&rows, empty), "");
    }

    #[test]
    fn extract_selection_unwraps_soft_wrapped_lines() {
        let rows = [
            make_row("Open https://accounts.example.com/o/oauth2/", true),
            make_row("v2/auth?client_id=abc&redirect_uri=http://lo", true),
            make_row("calhost:8080/cb&scope=openid in browser", false),
        ];
        let sel = Selection {
            anchor: GridPoint { row: 0, col: 5 },
            head: GridPoint { row: 2, col: 28 },
        };
        assert_eq!(
            extract_selection(&rows, sel),
            "https://accounts.example.com/o/oauth2/v2/auth?client_id=abc&redirect_uri=http://localhost:8080/cb&scope=openid"
        );
    }

    #[test]
    fn detected_url_handles_wrapped_urls_and_strips_trailing_punctuation() {
        let rows = [
            make_row("First: http://old.example.com.", false),
            make_row("Visit (https://accounts.example.com/o/oauth2/", true),
            make_row("v2/auth?client_id=abc&state=xyz).", false),
        ];
        assert_eq!(
            detect_last_url(&rows).as_deref(),
            Some("https://accounts.example.com/o/oauth2/v2/auth?client_id=abc&state=xyz")
        );

        let no_urls = [make_row("nothing to see here", false)];
        assert_eq!(detect_last_url(&no_urls), None);
    }

    #[test]
    fn url_at_matches_middle_row_of_wrapped_url() {
        let rows = [
            make_row("Visit https://accounts.example.com/o/oauth2/", true),
            make_row("v2/auth?client_id=abc&redirect_uri=http://lo", true),
            make_row("calhost:8080/cb&scope=openid.", false),
        ];
        let expected = "https://accounts.example.com/o/oauth2/v2/auth?client_id=abc&redirect_uri=http://localhost:8080/cb&scope=openid";

        // Hit on row 1 (middle wrapped row) returns the full unwrapped URL.
        assert_eq!(
            url_at(&rows, GridPoint { row: 1, col: 10 }).as_deref(),
            Some(expected)
        );
        // Hit on "Visit" before the URL returns None.
        assert_eq!(url_at(&rows, GridPoint { row: 0, col: 2 }), None);
        // Hit on the trailing '.' after the URL returns None.
        assert_eq!(url_at(&rows, GridPoint { row: 2, col: 28 }), None);
    }

    #[test]
    fn token_and_line_selection_span_wrapped_rows() {
        let rows = [
            make_row("Open https://accounts.example.com/o/oauth2/", true),
            make_row("v2/auth?state=123 now", false),
        ];
        let token = select_token_at(&rows, GridPoint { row: 1, col: 4 }).expect("token");
        assert_eq!(
            extract_selection(&rows, token),
            "https://accounts.example.com/o/oauth2/v2/auth?state=123"
        );

        let line = select_logical_line(&rows, 1).expect("line");
        assert_eq!(
            extract_selection(&rows, line),
            "Open https://accounts.example.com/o/oauth2/v2/auth?state=123 now"
        );
    }

    #[test]
    fn should_auto_open_url_skips_localhost_and_cli_opened_browser() {
        let google_url = "https://accounts.google.com/o/oauth2/auth?client_id=123";
        assert!(should_auto_open_url(
            "Open this link in a browser to log in with Google:\nhttps://accounts.google.com/o/oauth2/auth?client_id=123",
            google_url
        ));
        assert!(!should_auto_open_url(
            "If the browser didn't open, visit https://claude.ai/oauth",
            "https://claude.ai/oauth"
        ));
        assert!(!should_auto_open_url(
            "Listening on http://localhost:8080/callback",
            "http://localhost:8080/callback"
        ));
        assert!(!should_auto_open_url(
            "Listening on http://127.0.0.1:4321/cb",
            "http://127.0.0.1:4321/cb"
        ));
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_full_screen_program_gets_the_history_keys(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, px, size};
        use std::time::Duration;

        use super::TerminalView;

        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let mut owner = None;
        let frame = cx.open_window(size(px(600.), px(300.)), |window, app| {
            let view = app.new(|cx| {
                TerminalView::with_command(
                    dir.path().into(),
                    "/bin/sh",
                    &[
                        "-c",
                        "stty raw -echo; printf '\\033[?1049hready '; exec cat -v",
                    ],
                    window,
                    cx,
                )
            });
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        let wait = |cx: &mut gpui_kit::TestAppContext, text: &str| {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while !cx.read(|app| view.read(app).recent_text(100).contains(text)) {
                assert!(std::time::Instant::now() < deadline, "no {text}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait(cx, "ready");
        cx.update_window(frame.into(), |_, window, app| {
            view.read(app).focus_handle().focus(window, app);
            window.render_frame(app);
            window.press("shift-pageup", app);
            window.press("shift-pagedown", app);
            if !cfg!(target_os = "macos") {
                window.press("ctrl-shift-home", app);
                window.press("ctrl-shift-end", app);
            }
        })
        .unwrap();
        wait(cx, "^[[5;2~^[[6;2~");
        if !cfg!(target_os = "macos") {
            wait(cx, "^[[1;6H^[[1;6F");
        }
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn the_menu_has_t3_codes_rows_and_copies_only_a_selection(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        use gpui_kit::base::Root;

        use super::TerminalView;

        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let mut owner = None;
        let frame = cx.add_window(|window, app| {
            let view = app.new(|cx| {
                TerminalView::with_command(dir.path().into(), "/bin/cat", &[], window, cx)
            });
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            let weak = view.downgrade();
            let rows = view.read(app).menu_entries(&weak);
            assert_eq!(
                crate::menus::outline(&rows),
                ["Copy (off)", "Paste", "Select all", "Jump to latest"]
            );
            (rows[2].run.clone().unwrap())(window, app);
            assert!(!view.read(app).menu_entries(&weak)[0].disabled);
        })
        .unwrap();
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn keys_scroll_by_page_and_to_both_ends_and_select_everything(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, px, size};
        use std::time::Duration;

        use super::TerminalView;

        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let mut owner = None;
        let frame = cx.open_window(size(px(600.), px(300.)), |window, app| {
            let view = app.new(|cx| {
                TerminalView::with_command(
                    dir.path().into(),
                    "/bin/sh",
                    &["-c", "seq 1 200; sleep 30"],
                    window,
                    cx,
                )
            });
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !cx.read(|app| view.read(app).recent_text(1000).ends_with("200")) {
            assert!(std::time::Instant::now() < deadline, "no output");
            std::thread::sleep(Duration::from_millis(20));
        }
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            // The grid is measured while painting and applied after the frame.
        })
        .unwrap();
        cx.run_until_parked();
        let (start, end) = if cfg!(target_os = "macos") {
            ("cmd-shift-home", "cmd-shift-end")
        } else {
            ("ctrl-shift-home", "ctrl-shift-end")
        };
        let all = if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-shift-a"
        };
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |view, _| view.refresh());
            view.read(app).focus_handle().focus(window, app);
            window.render_frame(app);
            let (history, page) = {
                let view = view.read(app);
                (view.screen.total_scrollback, view.page() as usize)
            };
            assert!(history > page && page > 1);
            window.press("shift-pageup", app);
            assert_eq!(view.read(app).scroll_offset, page);
            window.press("shift-pagedown", app);
            assert_eq!(view.read(app).scroll_offset, 0);
            window.press(start, app);
            assert_eq!(view.read(app).scroll_offset, history);
            assert_eq!(view.read(app).screen.rows[0].text(), "1");
            window.press(end, app);
            assert_eq!(view.read(app).scroll_offset, 0);
            window.press(all, app);
            let copied = view.read(app).copy_text();
            assert!(copied.starts_with("1\n2\n") && copied.ends_with("199\n200"));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_plain_click_follows_a_link_and_a_drag_or_shift_click_does_not(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::base::Root;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{
            AppContext as _, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
            Point, point, px, size,
        };
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        use super::TerminalView;

        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let mut owner = None;
        let frame = cx.open_window(size(px(600.), px(300.)), |window, app| {
            let view = app.new(|cx| {
                TerminalView::with_command(
                    dir.path().into(),
                    "/bin/sh",
                    &["-c", "echo https://example.com/x; sleep 30"],
                    window,
                    cx,
                )
            });
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !cx.read(|app| view.read(app).recent_text(10).contains("example.com")) {
            assert!(std::time::Instant::now() < deadline, "no output");
            std::thread::sleep(Duration::from_millis(20));
        }
        cx.update_window(frame.into(), |_, window, app| window.render_frame(app))
            .unwrap();
        cx.run_until_parked();
        let opened = Arc::new(Mutex::new(Vec::new()));
        let seen = opened.clone();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |view, _| {
                view.refresh();
                view.set_link_opener(Arc::new(move |url, default_browser, _, _| {
                    seen.lock().unwrap().push((url.to_owned(), default_browser));
                }));
            });
            let metrics = CellMetrics::measure(window, app);
            let origin = view.read(app).grid_origin.get();
            let cell = |col: f32| {
                point(
                    origin.x + metrics.width * (col + 0.5),
                    origin.y + metrics.height * 0.5,
                )
            };
            let held = |command: bool, shift: bool| Modifiers {
                platform: command && cfg!(target_os = "macos"),
                control: command && !cfg!(target_os = "macos"),
                shift,
                ..Default::default()
            };
            let mut press = |from: Point<Pixels>, to: Point<Pixels>, modifiers: Modifiers| {
                view.update(app, |view, cx| {
                    let down = MouseDownEvent {
                        button: MouseButton::Left,
                        position: from,
                        modifiers,
                        click_count: 1,
                        first_mouse: false,
                    };
                    view.on_mouse_down(&down, window, cx);
                    let drag = MouseMoveEvent {
                        position: to,
                        pressed_button: Some(MouseButton::Left),
                        modifiers,
                    };
                    view.on_mouse_move(&drag, window, cx);
                    let up = MouseUpEvent {
                        button: MouseButton::Left,
                        position: to,
                        modifiers,
                        click_count: 1,
                    };
                    view.on_mouse_up(&up, window, cx);
                });
            };
            press(cell(2.), cell(2.), held(false, false));
            press(cell(2.), cell(9.), held(false, false));
            press(cell(2.), cell(2.), held(false, true));
            press(cell(2.), cell(2.), held(true, false));
        })
        .unwrap();
        cx.run_until_parked();
        let url = "https://example.com/x".to_owned();
        assert_eq!(*opened.lock().unwrap(), [(url.clone(), false), (url, true)]);
    }

    /// Output that never pauses must not hold the UI thread.
    #[cfg(unix)]
    #[gpui_kit::test]
    fn other_work_gets_a_turn_between_two_events(cx: &mut gpui_kit::TestAppContext) {
        use std::{cell::Cell, rc::Rc};

        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let (view, window) = cx.add_window_view(|window, cx| {
            super::TerminalView::with_command(dir.path().into(), "/bin/cat", &[], window, cx)
        });
        let (events, received) = async_channel::unbounded();
        for _ in 0..50 {
            events.try_send(super::TerminalEvent::Bell).unwrap();
        }
        let (waiting, seen) = (received.clone(), Rc::new(Cell::new(0)));
        let left = seen.clone();
        window.update(|_, app| {
            view.update(app, |view, cx| {
                view._events = super::TerminalView::listen(received, cx);
                cx.spawn(async move |_, _| seen.set(waiting.len())).detach();
            })
        });
        window.run_until_parked();
        assert!(left.get() > 40, "{} events left", left.get());
        assert!(events.is_empty());
    }
}
