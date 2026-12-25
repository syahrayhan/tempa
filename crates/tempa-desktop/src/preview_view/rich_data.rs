//! Bounded, inert data for the File Explorer's rich preview. This module does
//! not interpret formulas, Markdown, HTML or notebook MIME bundles.

use std::io::Read;
#[cfg(test)]
use std::{fs::File, path::Path};

use serde_json::Value;

const TABLE_BYTES: usize = 1024 * 1024;
const TABLE_ROWS: usize = 5_000;
const TABLE_COLUMNS: usize = 32;
const FIELD_CHARS: usize = 256;
const NOTEBOOK_BYTES: usize = 1024 * 1024;
const NOTEBOOK_CELLS: usize = 32;
const CELL_OUTPUTS: usize = 4;
const NOTEBOOK_CHARS: usize = 1_600;
const NOTEBOOK_LINES: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Table {
    pub rows: Vec<Vec<String>>,
    pub columns: usize,
    pub limited: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Notebook {
    pub cells: Vec<Cell>,
    pub total_cells: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Cell {
    pub kind: &'static str,
    pub source: String,
    pub outputs: Vec<(&'static str, String)>,
    pub omitted_outputs: usize,
}

fn read_prefix(file: impl Read, cap: usize) -> Result<(Vec<u8>, bool), String> {
    let mut bytes = Vec::new();
    file.take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let cut = bytes.len() > cap;
    bytes.truncate(cap);
    Ok((bytes, cut))
}

fn without_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
}

#[cfg(test)]
fn load_table(path: &Path, delimiter: char) -> Result<Table, String> {
    load_table_from(File::open(path).map_err(|e| e.to_string())?, delimiter)
}
pub(super) fn load_table_from(file: impl Read, delimiter: char) -> Result<Table, String> {
    let (bytes, cut) = read_prefix(file, TABLE_BYTES)?;
    let bytes = without_bom(&bytes);
    let valid = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if cut && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).expect("validated UTF-8 prefix")
        }
        Err(_) => return Err("CSV and TSV table preview requires UTF-8 text.".into()),
    };
    parse_table(valid, delimiter, cut)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Start,
    Plain,
    Quoted,
    Closed,
}

fn parse_table(text: &str, delimiter: char, cut: bool) -> Result<Table, String> {
    if text.contains('\0') {
        return Err("Table contains binary data.".into());
    }
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut columns = 0;
    let mut value = String::new();
    let mut length = 0;
    let mut fields = 0;
    let mut limited = cut;
    let mut state = Field::Start;
    let mut chars = text.chars().peekable();
    let mut record_started = false;
    while let Some(ch) = chars.next() {
        if rows.len() == TABLE_ROWS {
            limited = true;
            break;
        }
        record_started = true;
        match ch {
            '"' if state == Field::Start => {
                state = Field::Quoted;
                continue;
            }
            '"' if state == Field::Quoted => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    state = Field::Closed;
                    continue;
                }
            }
            '"' => return Err("Unexpected quote in a table cell.".into()),
            _ if state != Field::Quoted && (ch == delimiter || matches!(ch, '\r' | '\n')) => {
                if fields < TABLE_COLUMNS {
                    row.push(std::mem::take(&mut value));
                } else {
                    limited = true;
                }
                fields += 1;
                length = 0;
                state = Field::Start;
                if ch != delimiter {
                    if ch == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    columns = columns.max(row.len());
                    rows.push(std::mem::take(&mut row));
                    fields = 0;
                    record_started = false;
                }
                continue;
            }
            _ if state == Field::Closed => {
                return Err("Expected a separator after a quoted table cell.".into());
            }
            _ => {
                if state == Field::Start {
                    state = Field::Plain;
                }
            }
        }
        if state == Field::Quoted && ch == '\r' && chars.peek() == Some(&'\n') {
            chars.next();
        }
        if fields < TABLE_COLUMNS {
            length += 1;
            if length <= FIELD_CHARS {
                value.push(match ch {
                    '\n' | '\r' => '↵',
                    '\t' => '⇥',
                    _ => printable(ch),
                });
            } else if length == FIELD_CHARS + 1 {
                value.push('…');
                limited = true;
            }
        }
    }
    if !cut && rows.len() < TABLE_ROWS && record_started {
        if state == Field::Quoted {
            return Err("Unclosed quoted table cell.".into());
        }
        if fields < TABLE_COLUMNS {
            row.push(value);
        } else {
            limited = true;
        }
        columns = columns.max(row.len());
        rows.push(row);
    }
    Ok(Table {
        rows,
        columns,
        limited,
    })
}

/// Suppress control and bidi-override display effects without interpreting them.
fn printable(ch: char) -> char {
    if ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
        '�'
    } else {
        ch
    }
}

#[cfg(test)]
fn load_notebook(path: &Path) -> Result<Notebook, String> {
    load_notebook_from(File::open(path).map_err(|e| e.to_string())?)
}
pub(super) fn load_notebook_from(file: impl Read) -> Result<Notebook, String> {
    let (bytes, cut) = read_prefix(file, NOTEBOOK_BYTES)?;
    if cut {
        return Err("Notebook exceeds the 1 MiB static preview limit.".into());
    }
    parse_notebook(without_bom(&bytes))
}

fn parse_notebook(bytes: &[u8]) -> Result<Notebook, String> {
    let notebook: Value = serde_json::from_slice(bytes).map_err(|_| "Invalid notebook JSON.")?;
    if notebook["nbformat"].as_u64() != Some(4) {
        return Err("Only Jupyter notebook format 4 is supported.".into());
    }
    let cells = notebook["cells"]
        .as_array()
        .ok_or("Notebook has no cell list.")?;
    Ok(Notebook {
        total_cells: cells.len(),
        cells: cells.iter().take(NOTEBOOK_CELLS).map(parse_cell).collect(),
    })
}

fn parse_cell(cell: &Value) -> Cell {
    let kind = match cell["cell_type"].as_str() {
        Some("code") => "Code",
        Some("markdown") => "Markdown source",
        Some("raw") => "Raw source",
        _ => "Cell source",
    };
    let outputs = if kind == "Code" {
        cell["outputs"].as_array()
    } else {
        None
    };
    let shown: Vec<_> = outputs
        .into_iter()
        .flatten()
        .take(CELL_OUTPUTS)
        .filter_map(|o| {
            let (label, value) = match o["output_type"].as_str()? {
                "stream" => ("Saved stream", &o["text"]),
                "display_data" | "execute_result" => ("Saved plain text", &o["data"]["text/plain"]),
                "error" => ("Saved error", &o["evalue"]),
                _ => return None,
            };
            let value = excerpt(value);
            (!value.is_empty()).then_some((label, value))
        })
        .collect();
    Cell {
        kind,
        source: excerpt(&cell["source"]),
        omitted_outputs: outputs.map_or(0, Vec::len).saturating_sub(shown.len()),
        outputs: shown,
    }
}

/// Jupyter multiline strings are either a string or a list of string chunks.
/// Keep a shared bound across chunks and preserve source line/space semantics.
fn excerpt(input: &Value) -> String {
    let pieces = input.as_str().into_iter().chain(
        input
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    );
    let mut output = String::new();
    let mut lines = 1;
    for (length, ch) in pieces.flat_map(str::chars).enumerate() {
        if ch == '\n' {
            lines += 1;
        }
        if length == NOTEBOOK_CHARS || lines > NOTEBOOK_LINES {
            output.push('…');
            break;
        }
        match ch {
            '\r' => {}
            '\n' => output.push('\n'),
            '\t' => output.push_str("    "),
            _ => output.push(printable(ch)),
        }
    }
    output
}

use gpui_kit::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _,
    base::TestSupportExt as _,
    component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex},
    div,
    prelude::FluentBuilder as _,
    px, uniform_list,
};

use super::{Content, Palette, PreviewView, centered};
use crate::workspace::scrolls_sideways;

const NUMBER_W: f32 = 48.;
const CELL_W: f32 = 176.;

fn number(text: String, palette: Palette) -> gpui_kit::Div {
    div()
        .w(px(NUMBER_W))
        .flex_none()
        .px_2()
        .text_right()
        .text_color(palette.text_faint)
        .child(text)
}

fn cell(text: String, border: gpui_kit::Hsla) -> gpui_kit::Div {
    div()
        .w(px(CELL_W))
        .flex_none()
        .px_2()
        .py_1()
        .border_l_1()
        .border_color(border)
        .truncate()
        .child(text)
}

/// The first row heads the columns; only the rows on screen are drawn.
pub(super) fn render_table(
    table: &Table,
    palette: Palette,
    mono: SharedString,
    cx: &mut Context<PreviewView>,
) -> AnyElement {
    let Some(head) = table.rows.first() else {
        return centered(
            if table.limited {
                "No complete row within the preview limit."
            } else {
                "No rows to display."
            },
            palette,
        );
    };
    let border = cx.theme().border;
    let columns = table.columns;
    let header = h_flex()
        .flex_none()
        .border_b_1()
        .border_color(border)
        .bg(palette.surface)
        .font_medium()
        .child(number(String::new(), palette))
        .children((0..columns).map(|col| cell(head.get(col).cloned().unwrap_or_default(), border)));
    let rows =
        uniform_list(
            "preview-table-rows",
            table.rows.len() - 1,
            cx.processor(
                move |this: &mut PreviewView, range: std::ops::Range<usize>, _, _| {
                    let Content::Table(table) = &this.content else {
                        return Vec::new();
                    };
                    range
                        .filter_map(|ix| Some((ix, table.rows.get(ix + 1)?)))
                        .map(|(ix, row)| {
                            h_flex()
                                .border_b_1()
                                .border_color(border)
                                .when(ix % 2 == 1, |row| row.bg(palette.surface))
                                .child(number((ix + 1).to_string(), palette))
                                .children((0..table.columns).map(|col| {
                                    cell(row.get(col).cloned().unwrap_or_default(), border)
                                }))
                        })
                        .collect()
                },
            ),
        )
        .flex_1()
        .min_h_0();
    v_flex()
        .id("preview-data-table")
        .test_support()
        .size_full()
        .text_xs()
        .font_family(mono)
        .when(table.limited, |this| {
            this.child(div().flex_none().px_3().py_1().text_color(palette.warning).child(
                "Preview limited: only part of the file, rows, columns, or cell text is shown.",
            ))
        })
        .child(
            div()
                .id("preview-table-scroll")
                .flex_1()
                .min_h_0()
                .overflow_x_scroll()
                .on_scroll(scrolls_sideways)
                .child(
                    v_flex()
                        .h_full()
                        .min_w(px(NUMBER_W + CELL_W * columns as f32))
                        .child(header)
                        .child(rows),
                ),
        )
        .into_any_element()
}

pub(super) fn render_notebook(
    notebook: &Notebook,
    palette: Palette,
    mono: SharedString,
    cx: &App,
) -> AnyElement {
    // These are native text children rather than Markdown or WebKit. Links,
    // HTML fragments, JSON and code are never interpreted or opened.
    let plain = |text: String| {
        div()
            .text_xs()
            .font_family(mono.clone())
            .whitespace_normal()
            .child(text)
    };
    v_flex()
        .id("preview-data-notebook")
        .test_support()
        .p_4()
        .gap_3()
        .child(div().text_xs().text_color(palette.text_secondary).child(
            "Read-only notebook · source and saved plain-text outputs only · never executed",
        ))
        .when(notebook.cells.is_empty(), |this| {
            this.child(div().text_sm().child("This notebook is empty."))
        })
        .when(notebook.total_cells > notebook.cells.len(), |this| {
            this.child(div().text_xs().text_color(palette.warning).child(format!(
                "Showing first {} of {} cells.",
                notebook.cells.len(),
                notebook.total_cells
            )))
        })
        .children(notebook.cells.iter().enumerate().map(|(ix, cell)| {
            v_flex()
                .min_w_0()
                .gap_2()
                .p_3()
                .rounded(cx.theme().radius)
                .bg(palette.surface)
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .child(format!("{} · {}", ix + 1, cell.kind)),
                )
                .child(plain(if cell.source.is_empty() {
                    "(Empty cell)".into()
                } else {
                    cell.source.clone()
                }))
                .children(cell.outputs.iter().map(|(label, output)| {
                    v_flex()
                        .min_w_0()
                        .gap_1()
                        .p_2()
                        .rounded(cx.theme().radius)
                        .bg(palette.inset)
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.text_secondary)
                                .child(*label),
                        )
                        .child(plain(output.clone()))
                }))
                .when(cell.omitted_outputs != 0, |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(palette.text_faint)
                            .child(format!(
                                "{} non-text or additional saved outputs not shown",
                                cell.omitted_outputs
                            )),
                    )
                })
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_multiline_table_handles_delimiters_crlf_escapes_and_empty_fields() {
        let csv = concat!(
            "name,note,flag\r\n",
            "Ada,\"left,right\r\n\"\" quote\"\"\",\r\n",
            "\r\n",
            "=1+1,,x",
        );
        let table = parse_table(csv, ',', false).unwrap();
        assert_eq!(
            table.rows,
            [
                vec!["name", "note", "flag"],
                vec!["Ada", "left,right↵\" quote\"", ""],
                vec![""],
                vec!["=1+1", "", "x"],
            ]
        );
        assert_eq!(table.columns, 3);
        assert!(!table.limited);
        let tsv = parse_table("\"a\tb\"\t日本語\t", '\t', false).unwrap();
        assert_eq!(tsv.rows, [vec!["a⇥b", "日本語", ""]]);
    }

    #[test]
    fn table_handles_oversize_partial_ragged_and_malformed_input() {
        let n = (0..(TABLE_ROWS + 2)).map(|_| "a,b\n").collect::<String>();
        let table = parse_table(&n, ',', false).unwrap();
        assert_eq!(table.rows.len(), TABLE_ROWS);
        assert!(table.limited);
        let wide = format!(
            "{},{}",
            "ž".repeat(FIELD_CHARS + 2),
            ",".repeat(TABLE_COLUMNS)
        );
        let table = parse_table(&wide, ',', false).unwrap();
        assert_eq!(table.columns, TABLE_COLUMNS);
        assert_eq!(table.rows[0][0].chars().count(), FIELD_CHARS + 1);
        assert!(table.limited);
        let partial = parse_table("a,b\n1,\"half", ',', true).unwrap();
        assert_eq!(partial.rows, [vec!["a", "b"]]);
        assert!(partial.limited);
        assert!(parse_table("a,\"half", ',', false).is_err());
        assert!(parse_table("\"a\"bad,b", ',', false).is_err());
        assert!(parse_table("a\0b", ',', false).is_err());
        assert!(parse_table("", ',', false).unwrap().rows.is_empty());
    }

    #[test]
    fn table_file_loads_bom_and_ignores_a_utf8_character_split_by_the_byte_limit() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut contents = b"\xef\xbb\xbfalpha,beta\n".to_vec();
        contents.resize(TABLE_BYTES - 1, b'x');
        contents.extend_from_slice("日本語".as_bytes());
        std::fs::write(file.path(), contents).unwrap();
        let table = load_table(file.path(), ',').unwrap();
        assert_eq!(table.rows, [vec!["alpha", "beta"]]);
        assert!(table.limited);
        std::fs::write(file.path(), [0xff]).unwrap();
        assert!(load_table(file.path(), ',').unwrap_err().contains("UTF-8"));
    }

    #[test]
    fn notebook_includes_only_cell_source_and_approved_saved_plain_text() {
        let sample = serde_json::json!({
            "nbformat": 4,
            "metadata": {"private": "UNREACHABLE"},
            "cells": [
                {"cell_type":"markdown", "source": ["# hi\n", "<script>literal()</script>"]},
                {"cell_type":"code", "source":"print('hello')", "outputs":[
                    {"output_type":"stream", "text":["hello\n","there"]},
                    {"output_type":"execute_result","data":{"text/plain":"literal","text/html":"DO NOT LOAD"}},
                    {"output_type":"display_data","data":{"image/png":"DO NOT DECODE","text/html":"DO NOT LOAD"}},
                    {"output_type":"error","evalue":"expected","traceback":["DO NOT COPY TRACEBACK"]}
                ]},
                {"cell_type":"raw","source":"x","outputs":[{"output_type":"stream","text":"DO NOT COPY"}]}
            ]
        });
        let notebook = parse_notebook(sample.to_string().as_bytes()).unwrap();
        assert_eq!(notebook.cells[0].source, "# hi\n<script>literal()</script>");
        let cell = &notebook.cells[1];
        assert_eq!(
            cell.outputs,
            [
                ("Saved stream", "hello\nthere".into()),
                ("Saved plain text", "literal".into()),
                ("Saved error", "expected".into())
            ]
        );
        assert_eq!(cell.omitted_outputs, 1);
        assert!(notebook.cells[2].outputs.is_empty());
        assert!(!format!("{notebook:?}").contains("DO NOT"));
    }

    #[test]
    fn notebook_bounds_cells_outputs_and_pieces_and_rejects_invalid_json() {
        let long = "line\n".repeat(50);
        let cell = serde_json::json!({"cell_type":"code", "source":long, "outputs":
            vec![serde_json::json!({"output_type":"stream","text":"x".repeat(NOTEBOOK_CHARS+3)});CELL_OUTPUTS+1]});
        let notebook = serde_json::json!({"nbformat":4, "cells":vec![cell;NOTEBOOK_CELLS+1]});
        let n = parse_notebook(notebook.to_string().as_bytes()).unwrap();
        assert_eq!(n.cells.len(), NOTEBOOK_CELLS);
        assert_eq!(n.total_cells, NOTEBOOK_CELLS + 1);
        assert_eq!(n.cells[0].source.lines().count(), NOTEBOOK_LINES);
        assert_eq!(n.cells[0].outputs.len(), CELL_OUTPUTS);
        assert_eq!(n.cells[0].omitted_outputs, 1);
        assert!(n.cells[0].outputs[0].1.ends_with('…'));
        assert!(parse_notebook(b"{}").is_err());
        assert!(parse_notebook(b"notebook?").is_err());

        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(NOTEBOOK_BYTES as u64 + 1).unwrap();
        assert!(load_notebook(file.path()).unwrap_err().contains("1 MiB"));
    }
}
