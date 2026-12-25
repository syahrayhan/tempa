# syntect 5.3.0, patched

A copy of [syntect](https://github.com/trishume/syntect) 5.3.0 (MIT, see
`LICENSE.txt`), used through `[patch.crates-io]` in the workspace's `Cargo.toml`
by Perihelion and by GPUI Kit.

## Why

`ParseState::parse_line` of 5.3.0 never returns for some lines, such as
`a /* c */` with the JavaScript syntax `two-face` ships. That would freeze the
window, or lose a background thread for good.

## What differs

- `src/parsing/parser.rs`: the `set` guard of upstream's pull request
  [#706](https://github.com/trishume/syntect/pull/706), plus a limit on matches
  at one place that consume nothing, which ends every other loop.
- `src/parsing/regex.rs`: `parse_until`, for the UI thread: it gives up when its
  time is over, or at a pattern that is not compiled yet. Compiling one happens on
  first use and takes up to a tenth of a second.
- The same file: a search ends after 100,000 steps back, a tenth of the default.
  With that, one search over 200 bytes of Markdown prose took up to 28 ms.
- The same two files: patterns with the text of an earlier match filled in, such
  as the end of a Markdown fence, are kept (up to 200). 5.3.0 compiles one again
  for each search, up to a dozen times a word.
- `src/dumps.rs`: the syntaxes that come with syntect are left out, Perihelion uses
  the ones of `two-face`.
- `Cargo.toml`: only the features Perihelion builds.

Compare with `diff -r` against the published 5.3.0 to check.

## When to remove it

When a released syntect has the guard and `two-face` ships syntaxes in its
format. Upstream's main branch has both the guard and a new format.
