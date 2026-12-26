//! Embeddable terminal backend: a pseudo-terminal plus a VT emulator whose
//! screen a GUI can render as rows of styled text runs.
//!
//! The crate has no async runtime in its API. A [`Terminal`] is spawned with
//! [`Terminal::spawn`], which also returns an [`async_channel::Receiver`] of
//! [`TerminalEvent`]s. After a [`TerminalEvent::Wakeup`] the GUI calls
//! [`Terminal::snapshot`] to get a [`Screen`] to draw, and forwards keyboard
//! input through [`encode_key`] and [`Terminal::write`] (or [`Terminal::paste`]
//! for pasted text).
//!
//! PTY handling is done by `portable-pty` and escape-sequence parsing and the
//! cell grid by `alacritty_terminal`.

mod keys;
mod screen;
mod terminal;

pub use keys::{Modifiers, encode_key};
pub use screen::{Row, Screen, StyledRun, TermColor, ansi_palette};
pub use terminal::{Matches, Terminal, TerminalConfig, TerminalEvent};
