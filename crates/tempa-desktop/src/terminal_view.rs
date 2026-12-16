//! `TerminalView`: a GPUI view that renders an embedded terminal.
//!
//! The view owns a [`tempa_terminal::Terminal`] session. A background task
//! waits for the backend's events and re-snapshots the screen on each wakeup;
//! rendering draws that snapshot as one fixed-height row of styled text per
//! terminal row. The grid size follows the view's measured bounds, keyboard
//! input is encoded with [`encode_key`], and the mouse wheel scrolls the
//! scrollback.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;
use tempa_terminal::{
    Modifiers as KeyModifiers, Row, Screen, StyledRun, TermColor, Terminal, TerminalConfig,
    TerminalEvent, ansi_palette, encode_key,
};

use crate::theme::{Palette, palette};

actions!(
    tempa_terminal,
    [
        SendTab,
        SendBackTab,
        CopyScreen,
        PasteClipboard,
        SendInterrupt
    ]
);

/// Key context of the terminal's focused region.
const KEY_CONTEXT: &str = "TempaTerminal";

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
    focus_handle: FocusHandle,
    /// Dropping the task stops listening, which ends it with the view or on
    /// restart.
    _events: Task<()>,
}

impl EventEmitter<TerminalExited> for TerminalView {}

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
            status: Status::Running,
            screen: Screen::default(),
            title: None,
            scroll_offset: 0,
            scroll_remainder: px(0.),
            grid: None,
            measured_grid: Rc::default(),
            focus_handle: cx.focus_handle(),
            _events: Task::ready(()),
        }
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

    /// The handle that receives keyboard input.
    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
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

    /// Whether the child process is still running.
    pub fn is_alive(&self) -> bool {
        matches!(self.status, Status::Running)
            && self.terminal.as_ref().is_some_and(Terminal::is_alive)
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
        // Dropping the previous session kills its child and ends its task.
        self.terminal = None;
        self._events = Task::ready(());
        self.status = Status::Running;
        self.screen = Screen::default();
        self.title = None;
        self.scroll_offset = 0;
        self.scroll_remainder = px(0.);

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
                self._events = cx.spawn(async move |this, cx| {
                    while let Ok(event) = events.recv().await {
                        if this
                            .update(cx, |this, cx| this.handle_event(event, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                self.refresh();
            }
            Err(err) => {
                log::error!("failed to start the terminal: {err:#}");
                self.status = Status::Failed(format!("{err:#}").into());
            }
        }
    }

    fn handle_event(&mut self, event: TerminalEvent, cx: &mut Context<Self>) {
        match event {
            TerminalEvent::Wakeup => self.refresh(),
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

    fn write_bytes(&self, bytes: &[u8]) {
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
            self.scroll_to_bottom();
            self.write_bytes(&bytes);
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let line_height = CellMetrics::measure(window, cx).height;
        self.scroll_remainder += event.delta.pixel_delta(line_height).y;
        // Moving the content down reveals older output.
        let lines = (self.scroll_remainder / line_height).trunc();
        if lines != 0. {
            self.scroll_remainder -= line_height * lines;
            let max = self.screen.total_scrollback as f32;
            let offset = (self.scroll_offset as f32 + lines).clamp(0., max) as usize;
            if offset == self.scroll_offset {
                self.scroll_remainder = px(0.);
            } else {
                self.scroll_offset = offset;
                self.refresh();
                cx.notify();
            }
        }
        cx.stop_propagation();
    }

    fn copy_screen(&mut self, _: &CopyScreen, _: &mut Window, cx: &mut Context<Self>) {
        let text = visible_text(&self.screen.rows);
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
        self.scroll_to_bottom();
        if let Some(terminal) = &self.terminal {
            if let Err(err) = terminal.paste(&text) {
                log::debug!("terminal paste failed: {err}");
            }
            cx.notify();
        }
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

/// The text of the given rows without trailing spaces or empty lines.
fn visible_text(rows: &[Row]) -> String {
    let lines: Vec<String> = rows
        .iter()
        .map(|row| row.text().trim_end().to_string())
        .collect();
    let end = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map_or(0, |last| last + 1);
    lines[..end].join("\n")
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
        let theme = cx.theme();
        let font = font(theme.mono_font_family.clone());
        let font_size = theme.mono_font_size;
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
    ansi: [Hsla; 16],
}

impl Colors {
    fn new(palette: &Palette, cx: &App) -> Self {
        let theme = cx.theme();
        let dark = theme.is_dark();
        Self {
            foreground: theme.foreground,
            background: palette.terminal,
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
            bg = Some(self.foreground);
        } else if style.dim {
            color = color.opacity(DIM_OPACITY);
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

/// Builds the text and runs of one row, drawing the block cursor at column
/// `cursor`. Columns are counted in characters.
fn row_text(
    row: &Row,
    cursor: Option<usize>,
    colors: &Colors,
    metrics: &CellMetrics,
) -> (String, Vec<TextRun>) {
    let mut text = String::new();
    let mut runs = Vec::new();
    let mut push = |segment: &str, style: &StyledRun, cursor: bool| {
        if !segment.is_empty() {
            text.push_str(segment);
            runs.push(colors.text_run(segment.len(), style, cursor, metrics));
        }
    };

    let mut col = 0;
    for run in &row.runs {
        let width = run.text.chars().count();
        match cursor {
            Some(at) if (col..col + width).contains(&at) => {
                let (before, rest) = split_chars(&run.text, at - col);
                let (under, after) = split_chars(rest, 1);
                push(before, run, false);
                push(under, run, true);
                push(after, run, false);
            }
            _ => push(&run.text, run, false),
        }
        col += width;
    }
    if let Some(at) = cursor
        && at >= col
    {
        // The cursor is past the end of the trimmed row.
        let plain = StyledRun::default();
        push(&" ".repeat(at - col), &plain, false);
        push(" ", &plain, true);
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

        let rows: Vec<Div> = self
            .screen
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let cursor_col = cursor
                    .filter(|&(cursor_row, _)| focused && usize::from(cursor_row) == index)
                    .map(|(_, col)| usize::from(col));
                let line = div()
                    .w_full()
                    .h(metrics.height)
                    .flex_none()
                    .overflow_hidden();
                let (text, runs) = row_text(row, cursor_col, &colors, &metrics);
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
        let view = cx.weak_entity();
        let cell = metrics.clone();
        let measure = canvas(
            move |bounds, _, cx| {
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

        div()
            .id(("tempa-terminal", cx.entity_id()))
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll(cx.listener(Self::on_scroll))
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
            .on_action(cx.listener(Self::paste))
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
            )
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: the Kit glob also brings in a `test` macro that would
    // shadow Rust's `#[test]`.
    use super::{
        CellMetrics, Keystroke, Modifiers, Row, StyledRun, font, key_bytes, px, size, split_chars,
        visible_text,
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
}
