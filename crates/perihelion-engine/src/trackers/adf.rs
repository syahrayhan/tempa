//! Jira's rich text (Atlassian Document Format) to and from the Markdown Perihelion shows
//! and edits. Only what survives the way back is editable, so saving a description
//! never drops what Markdown can't say.

use serde_json::{Value, json};

const ATTACHMENT: &str = "(attachment, open in Jira to view)";
const TOO_DEEP: &str = "(nested too deeply, open in Jira to view)";
// Tracker text is other people's, and the tasks that read it run on small stacks,
// so nothing here recurses further than this.
const QUOTES: usize = 20;
/// The quotes, what sits in the deepest one, and some room.
const NODES: usize = QUOTES + 4;
/// More than one text can carry and still be written back.
const MARKS: usize = 8;
/// The longest link address looked for, so a line is not read over and over.
const ADDRESS: usize = 4096;

fn children(node: &Value) -> &[Value] {
    node["content"].as_array().map_or(&[], Vec::as_slice)
}

fn inline(node: &Value, depth: usize) -> String {
    if depth >= NODES {
        return TOO_DEEP.to_owned();
    }
    match node["type"].as_str().unwrap_or_default() {
        "text" => {
            let mut text = node["text"].as_str().unwrap_or_default().to_owned();
            let mut link = None;
            for mark in node["marks"].as_array().into_iter().flatten().take(MARKS) {
                match mark["type"].as_str().unwrap_or_default() {
                    "code" => text = format!("`{text}`"),
                    "strong" => text = format!("**{text}**"),
                    "em" => text = format!("*{text}*"),
                    "strike" => text = format!("~~{text}~~"),
                    "link" => link = mark["attrs"]["href"].as_str(),
                    _ => {}
                }
            }
            match link {
                Some(href) => format!("[{text}]({href})"),
                None => text,
            }
        }
        "hardBreak" => "\n".to_owned(),
        "mention" | "status" | "emoji" => node["attrs"]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        "inlineCard" => node["attrs"]["url"].as_str().unwrap_or_default().to_owned(),
        "mediaInline" => ATTACHMENT.to_owned(),
        _ => inlines(node, depth),
    }
}

fn inlines(node: &Value, depth: usize) -> String {
    let texts = children(node).iter().map(|node| inline(node, depth + 1));
    texts.collect()
}

fn list(node: &Value, depth: usize, marker: impl Fn(usize) -> String) -> String {
    let items = children(node).iter().enumerate().map(|(ix, item)| {
        let lead = marker(ix);
        let body = blocks(children(item), "\n", depth + 2);
        let pad = format!("\n{}", " ".repeat(lead.len()));
        format!("{lead}{}", body.replace('\n', &pad))
    });
    items.collect::<Vec<_>>().join("\n")
}

fn block(node: &Value, depth: usize) -> String {
    if depth >= NODES {
        return TOO_DEEP.to_owned();
    }
    match node["type"].as_str().unwrap_or_default() {
        "paragraph" => inlines(node, depth),
        "heading" => {
            let level = node["attrs"]["level"].as_u64().unwrap_or(1).clamp(1, 6);
            format!("{} {}", "#".repeat(level as usize), inlines(node, depth))
        }
        "bulletList" => list(node, depth, |_| "- ".to_owned()),
        "orderedList" => {
            let start = node["attrs"]["order"].as_u64().unwrap_or(1);
            list(node, depth, |ix| {
                format!("{}. ", start.saturating_add(ix as u64))
            })
        }
        "codeBlock" => {
            let code: String = children(node)
                .iter()
                .filter_map(|child| child["text"].as_str())
                .collect();
            let language = node["attrs"]["language"].as_str().unwrap_or_default();
            format!("```{language}\n{code}\n```")
        }
        "blockquote" | "panel" => {
            let body = blocks(children(node), "\n\n", depth + 1);
            let lines = body.lines().map(|line| format!("> {line}"));
            lines.collect::<Vec<_>>().join("\n")
        }
        "rule" => "---".to_owned(),
        "mediaSingle" | "mediaGroup" => ATTACHMENT.to_owned(),
        _ if node.get("content").is_some() => blocks(children(node), "\n\n", depth + 1),
        _ => inline(node, depth),
    }
}

fn blocks(nodes: &[Value], separator: &str, depth: usize) -> String {
    let texts = nodes.iter().map(|node| block(node, depth));
    let texts = texts.filter(|text| !text.is_empty());
    texts.collect::<Vec<_>>().join(separator)
}

/// Markdown for a description or comment body; empty for none.
pub(super) fn to_markdown(document: &Value) -> String {
    match document.as_str() {
        Some(text) => text.to_owned(),
        None => blocks(children(document), "\n\n", 0),
    }
}

/// Whether saving [`to_markdown`] of `document` would keep the whole of it.
pub(super) fn editable(document: &Value) -> bool {
    document.is_null()
        || children(document).is_empty()
        || (!too_deep(document) && plain(document) == plain(&from_markdown(&to_markdown(document))))
}

/// Whether `value` nests further than a readable document does. Does not recurse.
fn too_deep(value: &Value) -> bool {
    let mut left = vec![(value, 0)];
    while let Some((value, depth)) = left.pop() {
        // Each node is an object and its `content` array; a mark adds a few.
        if depth > NODES * 2 + 4 {
            return true;
        }
        match value {
            Value::Object(map) => left.extend(map.values().map(|value| (value, depth + 1))),
            Value::Array(items) => left.extend(items.iter().map(|value| (value, depth + 1))),
            _ => {}
        }
    }
    false
}

/// `node` without what Jira adds by itself and reads the same without.
fn plain(node: &Value) -> Value {
    match node {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, value)| {
                    !matches!(key.as_str(), "version" | "localId")
                        && !value.as_object().is_some_and(serde_json::Map::is_empty)
                })
                .map(|(key, value)| (key.clone(), plain(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(plain).collect()),
        other => other.clone(),
    }
}

fn text(value: &str, marks: &[Value]) -> Value {
    if marks.is_empty() {
        json!({ "type": "text", "text": value })
    } else {
        json!({ "type": "text", "text": value, "marks": marks })
    }
}

/// `**bold**`, `*emphasis*`, `~~struck~~`, `` `code` `` and `[text](address)`.
/// What one of them holds can't hold the same again, so this recurses a few deep.
fn spans(line: &str, marks: &[Value], out: &mut Vec<Value>) {
    let mut plain_from = 0;
    let mut at = 0;
    let flush = |out: &mut Vec<Value>, from: usize, to: usize| {
        if from < to {
            out.push(text(&line[from..to], marks));
        }
    };
    while at < line.len() {
        let rest = &line[at..];
        let wrapped = [
            ("**", "strong"),
            ("~~", "strike"),
            ("`", "code"),
            ("*", "em"),
        ]
        .into_iter()
        .find_map(|(sign, mark)| {
            let inner = rest.strip_prefix(sign)?;
            let end = inner.find(sign).filter(|end| *end > 0)?;
            Some((&inner[..end], mark, sign.len() * 2 + end))
        });
        if let Some((inner, mark, length)) = wrapped {
            flush(out, plain_from, at);
            let mut within = marks.to_vec();
            within.push(json!({ "type": mark }));
            if mark == "code" {
                out.push(text(inner, &within));
            } else {
                spans(inner, &within, out);
            }
            at += length;
            plain_from = at;
            continue;
        }
        if let Some((label, href, length)) = link(rest) {
            flush(out, plain_from, at);
            let mut within = marks.to_vec();
            within.push(json!({ "type": "link", "attrs": { "href": href } }));
            spans(label, &within, out);
            at += length;
            plain_from = at;
            continue;
        }
        at += rest.chars().next().map_or(1, char::len_utf8);
    }
    flush(out, plain_from, line.len());
}

fn link(rest: &str) -> Option<(&str, &str, usize)> {
    let inner = rest.strip_prefix('[')?;
    // The label ends at the first bracket, so brackets alone cost nothing.
    let (label, after) = inner.split_at(inner.find(['[', ']'])?);
    let after = after.strip_prefix("](")?;
    let near = &after.as_bytes()[..after.len().min(ADDRESS)];
    let href = &after[..near.iter().position(|byte| *byte == b')')?];
    let fine = !label.is_empty() && !href.is_empty();
    fine.then_some((label, href, label.len() + href.len() + 4))
}

fn paragraph(lines: &[&str]) -> Value {
    let mut content = Vec::new();
    for (ix, line) in lines.iter().enumerate() {
        if ix > 0 {
            content.push(json!({ "type": "hardBreak" }));
        }
        spans(line, &[], &mut content);
    }
    json!({ "type": "paragraph", "content": content })
}

/// The text of a list item line, and whether its list is numbered.
fn item(line: &str) -> Option<(bool, u64, &str)> {
    if let Some(text) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
        return Some((false, 1, text));
    }
    let (number, text) = line.split_once(". ")?;
    Some((true, number.parse().ok()?, text))
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|b| *b == b'#').count();
    let text = line[level..].strip_prefix(' ')?;
    (1..=6).contains(&level).then_some((level, text))
}

fn starts_block(line: &str) -> bool {
    line.trim().is_empty()
        || line.starts_with("```")
        || line.starts_with('>')
        || line == "---"
        || heading(line).is_some()
        || item(line).is_some()
}

/// The document Markdown describes: paragraphs, headings, flat lists, quotes, code
/// blocks and rules. Anything else stays text.
pub(super) fn from_markdown(markdown: &str) -> Value {
    document(markdown, 0)
}

/// [`from_markdown`] inside `quotes` quotes.
fn document(markdown: &str, quotes: usize) -> Value {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut content = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        if line.trim().is_empty() {
            at += 1;
        } else if let Some(language) = line.strip_prefix("```") {
            let end = lines[at + 1..].iter().position(|line| *line == "```");
            let end = end.map_or(lines.len(), |end| at + 1 + end);
            let mut node = json!({ "type": "codeBlock" });
            if !language.trim().is_empty() {
                node["attrs"] = json!({ "language": language.trim() });
            }
            let code = lines[at + 1..end].join("\n");
            if !code.is_empty() {
                node["content"] = json!([text(&code, &[])]);
            }
            content.push(node);
            at = end + 1;
        } else if line.starts_with('>') && quotes < QUOTES {
            let quoted: Vec<&str> = lines[at..]
                .iter()
                .map_while(|line| line.strip_prefix('>'))
                .map(|line| line.strip_prefix(' ').unwrap_or(line))
                .collect();
            at += quoted.len();
            let inner = document(&quoted.join("\n"), quotes + 1);
            content.push(json!({ "type": "blockquote", "content": inner["content"] }));
        } else if line == "---" {
            content.push(json!({ "type": "rule" }));
            at += 1;
        } else if let Some((level, title)) = heading(line) {
            let mut node = paragraph(&[title]);
            node["type"] = json!("heading");
            node["attrs"] = json!({ "level": level });
            content.push(node);
            at += 1;
        } else if let Some((numbered, start, _)) = item(line) {
            let items: Vec<Value> = lines[at..]
                .iter()
                .map_while(|line| item(line).filter(|item| item.0 == numbered))
                .map(|(_, _, text)| json!({ "type": "listItem", "content": [paragraph(&[text])] }))
                .collect();
            at += items.len();
            let kind = if numbered {
                "orderedList"
            } else {
                "bulletList"
            };
            let mut node = json!({ "type": kind, "content": items });
            if numbered && start != 1 {
                node["attrs"] = json!({ "order": start });
            }
            content.push(node);
        } else {
            let more = lines[at + 1..]
                .iter()
                .take_while(|line| !starts_block(line))
                .count();
            content.push(paragraph(&lines[at..=at + more]));
            at += more + 1;
        }
    }
    json!({ "version": 1, "type": "doc", "content": content })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_markdown_can_say_survives_the_way_back() {
        let markdown = "# Steps\n\nOpen **the** app, *then* `run` it\nand see [docs](https://x.test/a).\n\n- one\n- two\n\n2. three\n3. four\n\n> quoted\n\n---\n\n```rust\nfn main() {}\n```";
        let document = from_markdown(markdown);
        assert_eq!(to_markdown(&document), markdown);
        assert!(editable(&document));
    }

    #[test]
    fn what_markdown_cannot_say_keeps_the_description_read_only() {
        let table = json!({"version":1,"type":"doc","content":[{"type":"table","content":[
            {"type":"tableRow","content":[{"type":"tableCell","content":[
                {"type":"paragraph","content":[{"type":"text","text":"a"}]}]}]}]}]});
        assert_eq!(to_markdown(&table), "a");
        assert!(!editable(&table));
        let mention = json!({"version":1,"type":"doc","content":[{"type":"paragraph","content":[
            {"type":"mention","attrs":{"id":"1","text":"@Sam"}}]}]});
        assert!(!editable(&mention));
        // Literal stars would come back as emphasis.
        let stars = json!({"version":1,"type":"doc","content":[{"type":"paragraph","content":[
            {"type":"text","text":"a *b* c"}]}]});
        assert!(!editable(&stars));
        assert!(editable(&Value::Null));
    }

    #[test]
    fn text_nested_without_end_neither_overflows_nor_takes_long() {
        // Built by moving, and never dropped: a `Value` this deep recurses in both.
        let mut deep = json!({"type":"paragraph","content":[{"type":"text","text":"a"}]});
        for ix in 0..10_000 {
            let kind = ["blockquote", "bulletList", "listItem", "panel"][ix % 4];
            let mut node = serde_json::Map::new();
            node.insert("type".to_owned(), kind.into());
            node.insert("content".to_owned(), Value::Array(vec![deep]));
            deep = Value::Object(node);
        }
        let mut doc = serde_json::Map::new();
        doc.insert("content".to_owned(), Value::Array(vec![deep]));
        let deep = std::mem::ManuallyDrop::new(Value::Object(doc));
        let marks = vec![json!({"type":"strong"}); 50_000];
        let marked = json!({"type":"doc","content":[{"type":"paragraph","content":[
            {"type":"text","text":"a","marks":marks}]}]});
        let arrows = format!("{}deep", ">".repeat(32_000));
        let quoted = json!({"type":"doc","content":[{"type":"paragraph","content":[
            {"type":"text","text":arrows}]}]});
        let brackets = "[".repeat(400_000);
        let halves = "[a](".repeat(8_000);
        let small = std::thread::Builder::new().stack_size(512 * 1024);
        let started = std::time::Instant::now();
        std::thread::scope(|scope| {
            let read = small.spawn_scoped(scope, || {
                let document = from_markdown(&arrows);
                // The deeper `>` stay text.
                let markdown = to_markdown(&document);
                assert!(markdown.starts_with(&"> ".repeat(QUOTES)));
                assert!(markdown.ends_with(">>>deep"));
                assert!(!editable(&quoted));
                assert!(to_markdown(&deep).contains(TOO_DEEP));
                assert!(!editable(&deep));
                assert!(to_markdown(&marked).len() < 100);
                assert!(!editable(&marked));
                from_markdown(&brackets);
                from_markdown(&halves);
            });
            read.unwrap().join().unwrap();
        });
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }
}
