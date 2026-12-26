//! Renderable screen model and the conversion from the emulator grid.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::Color;

/// A terminal colour as stored in a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TermColor {
    /// The terminal's default foreground or background colour.
    #[default]
    Default,
    /// An entry of the 256-colour palette. Indices 0 to 15 are the base and
    /// bright ANSI colours, which a GUI normally maps to its own theme; the
    /// rest can be resolved with [`ansi_palette`].
    Indexed(u8),
    /// A 24-bit colour.
    Rgb(u8, u8, u8),
}

/// A maximal run of adjacent cells that share one style.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StyledRun {
    /// The text of the run. Wide characters appear once.
    pub text: String,
    /// Foreground colour.
    pub fg: TermColor,
    /// Background colour.
    pub bg: TermColor,
    /// Bold (increased intensity).
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// Any kind of underline.
    pub underline: bool,
    /// Foreground and background are meant to be swapped when drawing.
    pub inverse: bool,
    /// Dim (decreased intensity).
    pub dim: bool,
}

/// One row of the screen, with trailing blank cells trimmed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Row {
    /// Styled runs from left to right. Empty for a blank row.
    pub runs: Vec<StyledRun>,
    /// Whether this row soft-wrapped onto the next row.
    pub wrapped: bool,
}

impl Row {
    /// The row's text without styling.
    pub fn text(&self) -> String {
        self.runs.iter().map(|run| run.text.as_str()).collect()
    }
}

/// A point-in-time copy of what a terminal shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Screen {
    /// One entry per visible line, top to bottom.
    pub rows: Vec<Row>,
    /// Cursor position as `(row, col)` within `rows`. `None` when the
    /// application hid the cursor or the view is scrolled away from it.
    pub cursor: Option<(u16, u16)>,
    /// Width of the terminal in columns.
    pub cols: u16,
    /// Number of history lines above the live screen.
    pub total_scrollback: usize,
    /// Where the line given to [`Terminal::pin`](crate::Terminal::pin) is now,
    /// counted from the oldest, while it is retained.
    pub pinned_line: Option<usize>,
    /// The window title set by the application, if any.
    pub title: Option<String>,
}

/// Returns the RGB value of an entry of the standard xterm 256-colour palette.
///
/// Entries 0 to 15 use the classic xterm values, 16 to 231 are the 6x6x6
/// colour cube and 232 to 255 the grey ramp.
pub fn ansi_palette(index: u8) -> (u8, u8, u8) {
    const BASE: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (205, 0, 0),
        (0, 205, 0),
        (205, 205, 0),
        (0, 0, 238),
        (205, 0, 205),
        (0, 205, 205),
        (229, 229, 229),
        (127, 127, 127),
        (255, 0, 0),
        (0, 255, 0),
        (255, 255, 0),
        (92, 92, 255),
        (255, 0, 255),
        (0, 255, 255),
        (255, 255, 255),
    ];
    match index {
        0..=15 => BASE[index as usize],
        16..=231 => {
            let n = index - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
            (level(n / 36), level((n / 6) % 6), level(n % 6))
        }
        232..=255 => {
            let v = 8 + 10 * (index - 232);
            (v, v, v)
        }
    }
}

fn convert_color(color: Color) -> TermColor {
    match color {
        Color::Spec(rgb) => TermColor::Rgb(rgb.r, rgb.g, rgb.b),
        Color::Indexed(index) => TermColor::Indexed(index),
        // Named colours: 0..=15 are the ANSI colours, 256.. are the special
        // foreground/background/cursor colours and the dim ANSI variants.
        Color::Named(named) => match named as usize {
            index @ 0..=15 => TermColor::Indexed(index as u8),
            index @ 259..=266 => TermColor::Indexed((index - 259) as u8),
            _ => TermColor::Default,
        },
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Style {
    fg: TermColor,
    bg: TermColor,
    bold: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
    dim: bool,
}

impl Style {
    fn of(cell: &Cell) -> Self {
        Self {
            fg: convert_color(cell.fg),
            bg: convert_color(cell.bg),
            bold: cell.flags.contains(Flags::BOLD),
            italic: cell.flags.contains(Flags::ITALIC),
            underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
            inverse: cell.flags.contains(Flags::INVERSE),
            dim: cell.flags.contains(Flags::DIM),
        }
    }

    fn into_run(self, text: String) -> StyledRun {
        StyledRun {
            text,
            fg: self.fg,
            bg: self.bg,
            bold: self.bold,
            italic: self.italic,
            underline: self.underline,
            inverse: self.inverse,
            dim: self.dim,
        }
    }
}

fn build_row(row: &alacritty_terminal::grid::Row<Cell>, cols: usize) -> Row {
    let mut cells: Vec<(Style, String)> = Vec::with_capacity(cols);
    for col in 0..cols {
        let cell = &row[Column(col)];
        // The right half of a wide character and the padding left at the end
        // of a line when a wide character wraps carry no text of their own.
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        let mut text = String::new();
        text.push(if cell.c == '\0' || cell.flags.contains(Flags::HIDDEN) {
            ' '
        } else {
            cell.c
        });
        if let Some(extra) = cell.zerowidth() {
            text.extend(extra);
        }
        cells.push((Style::of(cell), text));
    }

    while let Some((style, text)) = cells.last() {
        let blank =
            text == " " && style.bg == TermColor::Default && !style.inverse && !style.underline;
        if !blank {
            break;
        }
        cells.pop();
    }

    let mut runs: Vec<(Style, StyledRun)> = Vec::new();
    for (style, text) in cells {
        match runs.last_mut() {
            Some((last, run)) if *last == style => run.text.push_str(&text),
            _ => runs.push((style, style.into_run(text))),
        }
    }
    Row {
        runs: runs.into_iter().map(|(_, run)| run).collect(),
        wrapped: cols > 0 && row[Column(cols - 1)].flags.contains(Flags::WRAPLINE),
    }
}

/// The last `max` lines of history and screen as plain text, oldest first,
/// without trailing spaces or trailing empty lines.
pub(crate) fn recent_lines<T: EventListener>(term: &Term<T>, max: usize) -> Vec<String> {
    let grid = term.grid();
    let rows = term.screen_lines() as i32;
    let cols = term.columns();
    let history = term.history_size() as i32;
    let mut lines: Vec<String> = (-history..rows)
        .map(|r| {
            build_row(&grid[Line(r)], cols)
                .text()
                .trim_end()
                .to_string()
        })
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let start = lines.len().saturating_sub(max);
    lines.split_off(start)
}

/// The text of each retained row, scrollback and screen, the oldest first.
pub(crate) fn row_texts<T: EventListener>(term: &Term<T>) -> Vec<String> {
    let grid = term.grid();
    let cols = term.columns();
    let history = term.history_size() as i32;
    (-history..term.screen_lines() as i32)
        .map(|line| build_row(&grid[Line(line)], cols).text())
        .collect()
}

/// The emulator's selection, which nothing else here uses, on the first cell of
/// a row: the emulator moves it as output scrolls. A pin shows in
/// [`Screen::pinned_line`], an anchor does not.
const PIN: SelectionType = SelectionType::Simple;
const ANCHOR: SelectionType = SelectionType::Block;

fn follow(ty: SelectionType, at: Line) -> Selection {
    let cell = Point::new(at, Column(0));
    let mut selection = Selection::new(ty, cell, Side::Left);
    selection.update(cell, Side::Right);
    selection
}

/// The row followed, counted from the oldest, while it is retained.
fn followed<T: EventListener>(term: &Term<T>) -> Option<usize> {
    let range = term.selection.as_ref()?.to_range(term)?;
    Some((range.start.line.0 + term.history_size() as i32) as usize)
}

pub(crate) fn pinned<T: EventListener>(term: &Term<T>) -> Option<usize> {
    followed(term).filter(|_| term.selection.as_ref().is_some_and(|it| it.ty == PIN))
}

/// A row followed from now on, to tell later how far the rows moved: the pinned
/// one, else the newest that no program can write to any more.
pub(crate) fn anchor<T: EventListener>(term: &mut Term<T>) -> Option<usize> {
    if pinned(term).is_none() {
        term.selection = (term.history_size() > 0).then(|| follow(ANCHOR, Line(-1)));
    }
    followed(term)
}

/// Pins the row that was `line` when [`anchor`] gave `anchor`, if it still reads
/// `text`.
pub(crate) fn pin_row<T: EventListener>(
    term: &mut Term<T>,
    line: usize,
    anchor: Option<usize>,
    text: &str,
) {
    // Without an anchor there was no history, so nothing was dropped.
    let moved = anchor.map_or(Some(0), |then| Some(followed(term)? as i32 - then as i32));
    let history = term.history_size() as i32;
    term.selection = moved
        .map(|moved| Line(line as i32 + moved - history))
        .filter(|at| (-history..term.screen_lines() as i32).contains(&at.0))
        .filter(|&at| build_row(&term.grid()[at], term.columns()).text() == text)
        .map(|at| follow(PIN, at));
}

/// All retained history and screen as plain text, with soft-wrapped rows
/// joined, without trailing spaces or trailing empty lines.
pub(crate) fn all_text<T: EventListener>(term: &Term<T>) -> String {
    let grid = term.grid();
    let cols = term.columns();
    let mut text = String::new();
    for line in -(term.history_size() as i32)..term.screen_lines() as i32 {
        let row = build_row(&grid[Line(line)], cols);
        if row.wrapped {
            text.push_str(&row.text());
        } else {
            text.push_str(row.text().trim_end());
            text.push('\n');
        }
    }
    text.truncate(text.trim_end_matches('\n').len());
    text
}

/// Copies the visible part of the grid, scrolled `scroll_offset` lines into
/// history (clamped to the available history).
pub(crate) fn build_screen<T: EventListener>(
    term: &Term<T>,
    scroll_offset: usize,
    title: Option<String>,
) -> Screen {
    let grid = term.grid();
    let rows = term.screen_lines();
    let cols = term.columns();
    let history = term.history_size();
    let offset = scroll_offset.min(history);

    let screen_rows = (0..rows)
        .map(|r| build_row(&grid[Line(r as i32 - offset as i32)], cols))
        .collect();

    let cursor = if term.mode().contains(TermMode::SHOW_CURSOR) {
        let point = grid.cursor.point;
        let row = point.line.0 + offset as i32;
        let mut col = point.column.0;
        if col > 0 && grid[point].flags.contains(Flags::WIDE_CHAR_SPACER) {
            col -= 1;
        }
        (0..rows as i32)
            .contains(&row)
            .then_some((row as u16, col as u16))
    } else {
        None
    };

    Screen {
        rows: screen_rows,
        cursor,
        cols: cols as u16,
        total_scrollback: history,
        pinned_line: pinned(term),
        title,
    }
}
