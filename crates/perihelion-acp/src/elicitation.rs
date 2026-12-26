//! `elicitation/create`: a question the agent asks the user, either a form or a
//! link. A form becomes questions the way T3 Code's `elicitationForm.ts` does
//! it, and the answers become the typed content the agent asked for.
//!
//! Everything here comes from the agent. What is shown is cut to a limit and
//! has no control or bidirectional character; what is sent back is the exact
//! value the agent offered or the user typed.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value, json};

/// Most fields one form may have.
const MAX_FIELDS: usize = 32;
/// Most options one question may offer.
const MAX_OPTIONS: usize = 64;
/// Longest value (or field name) sent back as it came; a longer one is refused.
const MAX_VALUE: usize = 4096;
const MAX_MESSAGE: usize = 16 * 1024;
const MAX_QUESTION: usize = 4000;
const MAX_LABEL: usize = 200;
const MAX_DESCRIPTION: usize = 1000;
const MAX_URL: usize = 4096;
/// An integer past this does not survive a trip through a JSON number.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
/// The option codex-acp adds to a question whose note is the own answer.
const NONE_OF_THE_ABOVE: &str = "None of the above";

/// What the agent asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Elicitation {
    /// Questions to answer.
    Form(Form),
    /// A page to visit.
    Link(Link),
}

/// A page the agent asks the user to visit. Opened only by the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// The agent's id for this visit.
    pub id: String,
    /// `https`, or `http` on this computer; nothing else is taken.
    pub url: String,
    /// The host the link goes to, to show before it is opened.
    pub host: String,
}

/// One choice of a question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionOption {
    /// What the option is called.
    pub label: String,
    /// What it means, empty when the agent said nothing more.
    pub description: String,
    /// What the agent suggests it looks like, as Markdown.
    pub preview: String,
    /// The value sent back.
    pub value: String,
}

/// What kind of answer a question takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionKind {
    /// Typed words.
    Text,
    /// A number, a whole one when `integer`.
    Number {
        /// Whether only whole numbers are taken.
        integer: bool,
    },
    /// One of the options.
    One,
    /// Any of the options, within the limits.
    Many,
}

/// One question of a form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// The field it fills in.
    pub id: String,
    /// A short name for it.
    pub header: String,
    /// The question, as Markdown.
    pub text: String,
    /// What can be picked.
    pub options: Vec<QuestionOption>,
    /// What kind of answer it takes.
    pub kind: QuestionKind,
    /// Fewest options to pick, when more than none are needed.
    pub min_selections: usize,
    /// Most options to pick.
    pub max_selections: usize,
    /// Whether it has to be answered before the rest can be sent.
    pub required: bool,
    /// Whether the user may type an answer of their own, and attach files.
    pub custom: bool,
    /// Whether the answer is a secret: masked and kept nowhere.
    pub secret: bool,
    /// What the agent says it will use when nothing is given.
    pub default: Option<String>,
}

impl Question {
    /// Whether `text` is a usable typed answer. A number has to be one.
    pub fn accepts(&self, text: &str) -> bool {
        match self.kind {
            QuestionKind::Number { integer } => number(text, integer).is_some(),
            _ => true,
        }
    }
}

/// The user's answer to one question.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Answer {
    /// Values of the options picked.
    pub chosen: Vec<String>,
    /// Typed words.
    pub text: Option<String>,
}

/// An answer can be a secret, so it is never printed.
impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Answer(..)")
    }
}

/// The answers of a form, by question id.
pub type Answers = BTreeMap<String, Answer>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Companion {
    /// Index of the field that takes the typed words.
    field: usize,
    /// codex-acp's note: the pick stays, with "None of the above" when there is none.
    note: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Field {
    id: String,
    kind: QuestionKind,
    /// Values offered, for a choice.
    values: Vec<String>,
    /// A yes or no field, sent back as a JSON boolean.
    boolean: bool,
    companion: Option<Companion>,
}

/// A form as the user answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Form {
    /// What the agent asked, to show as its words.
    pub message: String,
    /// The questions, in the order of the form.
    pub questions: Vec<Question>,
    fields: Vec<Field>,
}

impl Form {
    /// The typed content of an accepted form. `None` when a question that must
    /// be answered is not, or an answer does not fit its field.
    pub fn content(&self, answers: &Answers) -> Option<Map<String, Value>> {
        let mut content = Map::new();
        for question in &self.questions {
            let index = self.fields.iter().position(|f| f.id == question.id)?;
            let field = &self.fields[index];
            let answer = answers.get(&question.id);
            let mut chosen: Vec<String> = Vec::new();
            for value in answer.into_iter().flat_map(|a| &a.chosen) {
                if field.values.contains(value) && !chosen.contains(value) {
                    chosen.push(value.clone());
                }
            }
            let text = answer
                .and_then(|a| a.text.as_deref())
                .filter(|text| question.custom && !text.trim().is_empty());
            let mut given = false;
            match field.kind {
                QuestionKind::Text => {
                    if let Some(text) = text {
                        content.insert(field.id.clone(), json!(text));
                        given = true;
                    }
                }
                QuestionKind::Number { integer } => {
                    if let Some(text) = text {
                        content.insert(field.id.clone(), number(text, integer)?);
                        given = true;
                    }
                }
                QuestionKind::One | QuestionKind::Many => {
                    let note = field.companion.filter(|c| c.note);
                    if let (Some(_), Some(_), true) = (note, text, chosen.is_empty())
                        && field.values.iter().any(|v| v == NONE_OF_THE_ABOVE)
                    {
                        chosen.push(NONE_OF_THE_ABOVE.to_owned());
                    }
                    if !chosen.is_empty() {
                        if field.boolean {
                            content.insert(field.id.clone(), json!(chosen[0] == "true"));
                        } else if field.kind == QuestionKind::One {
                            content.insert(field.id.clone(), json!(chosen[0]));
                        } else {
                            if chosen.len() < question.min_selections
                                || chosen.len() > question.max_selections
                            {
                                return None;
                            }
                            content.insert(field.id.clone(), json!(chosen));
                        }
                        given = true;
                    }
                    if let Some(text) = text {
                        match field.companion {
                            Some(companion) => {
                                let other = &self.fields[companion.field];
                                content.insert(other.id.clone(), json!(text));
                                given = true;
                            }
                            // The one field takes any value: the typed words,
                            // which name the pick when files come with one,
                            // stand in its place.
                            None => {
                                content.insert(field.id.clone(), json!(text));
                                given = true;
                            }
                        }
                    }
                    // An empty selection answers "none" unless a choice is demanded.
                    if !given && field.kind == QuestionKind::Many && !question.required {
                        content.insert(field.id.clone(), json!([]));
                        given = true;
                    }
                }
            }
            if !given && question.required {
                return None;
            }
        }
        Some(content)
    }
}

/// A form or link that can't be shown, in words for the agent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Unshowable(pub(crate) String);

fn refuse<T>(why: &str) -> Result<T, Unshowable> {
    Err(Unshowable(format!("Perihelion can't show this: {why}")))
}

fn number(text: &str, integer: bool) -> Option<Value> {
    let text = text.trim();
    if integer {
        if let Ok(whole) = text.parse::<i64>() {
            return Some(json!(whole));
        }
        let whole = text.parse::<f64>().ok()?;
        return (whole.fract() == 0.0 && whole.abs() <= MAX_SAFE_INTEGER)
            .then(|| json!(whole as i64));
    }
    let number = text.parse::<f64>().ok()?;
    number.is_finite().then(|| json!(number))
}

/// Characters that change or hide what is around them.
fn unseen(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{61c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{180e}'
            | '\u{200b}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

/// `text` as Markdown to show: line breaks and tabs stay.
fn block(text: &str, max: usize) -> String {
    let mut out: String = text
        .chars()
        .filter(|&c| (c == '\n' || c == '\t' || !c.is_control()) && !unseen(c))
        .take(max)
        .collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out.trim().to_owned()
}

/// `text` as a one-line label.
fn line(text: &str, max: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    block(&words.join(" "), max)
}

fn text_of<'a>(object: &'a Value, key: &str) -> Option<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

fn count(object: &Value, key: &str) -> Option<usize> {
    object
        .get(key)
        .and_then(Value::as_u64)
        .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
}

/// The options of a titled (`oneOf`, `anyOf`) or plain (`enum`) list.
fn options(list: Option<&Value>, titled: bool) -> Result<Vec<QuestionOption>, Unshowable> {
    let Some(list) = list.and_then(Value::as_array).filter(|l| !l.is_empty()) else {
        return refuse("a choice with no options");
    };
    if list.len() > MAX_OPTIONS {
        return refuse("a choice with too many options");
    }
    let mut out = Vec::new();
    let mut labels = HashSet::new();
    for entry in list {
        let value = if titled {
            entry.get("const").and_then(Value::as_str)
        } else {
            entry.as_str()
        };
        let Some(value) = value else {
            return refuse("an option with no text value");
        };
        if value.len() > MAX_VALUE {
            return refuse("an option that is too long");
        }
        let mut label = line(text_of(entry, "title").unwrap_or(value), MAX_LABEL);
        // Two options that read the same are told apart by their exact values.
        if label.is_empty() || !labels.insert(label.clone()) {
            label = line(&Value::from(value).to_string(), MAX_LABEL);
            if !labels.insert(label.clone()) {
                return refuse("two options that look the same");
            }
        }
        let preview = entry
            .pointer("/_meta/_claude~1askUserQuestionOption/preview")
            .and_then(Value::as_str)
            .unwrap_or_default();
        out.push(QuestionOption {
            description: line(
                text_of(entry, "description").unwrap_or_default(),
                MAX_DESCRIPTION,
            ),
            preview: block(preview, MAX_DESCRIPTION * 2),
            value: value.to_owned(),
            label,
        });
    }
    Ok(out)
}

struct Parsed<'a> {
    field: Field,
    property: &'a Value,
    options: Vec<QuestionOption>,
}

fn parse_field<'a>(id: &str, property: &'a Value) -> Result<Parsed<'a>, Unshowable> {
    let kind = property.get("type").and_then(Value::as_str);
    let mut offered = Vec::new();
    let boolean = kind == Some("boolean");
    let kind = match kind {
        Some("string") => {
            let one_of = property.get("oneOf").filter(|v| !v.is_null());
            let enums = property.get("enum").filter(|v| !v.is_null());
            if one_of.is_none() && enums.is_none() {
                QuestionKind::Text
            } else {
                offered = options(one_of.or(enums), one_of.is_some())?;
                QuestionKind::One
            }
        }
        Some("array") => {
            let items = property.get("items");
            let item_type = items.and_then(|i| i.get("type")).and_then(Value::as_str);
            offered = match item_type {
                Some("string") => options(items.and_then(|i| i.get("enum")), false)?,
                None => options(items.and_then(|i| i.get("anyOf")), true)?,
                Some(_) => return refuse("a list of something other than text"),
            };
            QuestionKind::Many
        }
        Some("boolean") => {
            offered = [("Yes", "true"), ("No", "false")]
                .map(|(label, value)| QuestionOption {
                    label: label.to_owned(),
                    description: String::new(),
                    preview: String::new(),
                    value: value.to_owned(),
                })
                .to_vec();
            QuestionKind::One
        }
        Some("number") => QuestionKind::Number { integer: false },
        Some("integer") => QuestionKind::Number { integer: true },
        _ => return refuse("a field of an unknown type"),
    };
    Ok(Parsed {
        field: Field {
            id: id.to_owned(),
            kind,
            values: offered.iter().map(|o| o.value.clone()).collect(),
            boolean,
            companion: None,
        },
        property,
        options: offered,
    })
}

/// The field that takes the typed answer of the choice `id`: T3's `__other`
/// and `_other`, codex-acp's note and claude-agent-acp's `question_<n>_custom`.
fn companion_of(id: &str, fields: &[Parsed], required: &HashSet<&str>) -> Option<Companion> {
    let position = fields.iter().position(|f| f.field.id == id)?;
    let text_field =
        |f: &&Parsed| f.field.kind == QuestionKind::Text && !required.contains(f.field.id.as_str());
    // codex-acp marks its note with the question it belongs to.
    if let Some(note) = fields.iter().position(|f| {
        text_field(&f)
            && f.property
                .pointer("/_meta/codex/role")
                .and_then(Value::as_str)
                == Some("user_note")
            && f.property
                .pointer("/_meta/codex/questionId")
                .and_then(Value::as_str)
                == Some(id)
    }) {
        return Some(Companion {
            field: note,
            note: true,
        });
    }
    let multi = fields[position].field.kind == QuestionKind::Many;
    let claude = id.strip_prefix("question_").is_some().then(|| {
        fields.iter().position(|f| {
            f.field.id == format!("{id}_custom")
                && text_field(&f)
                && f.property.get("title").and_then(Value::as_str) == Some("Other")
        })
    });
    if let Some(field) = claude.flatten() {
        return Some(Companion { field, note: false });
    }
    // Elsewhere a list keeps both fields: it can answer with picks and words.
    if multi || required.contains(id) {
        return None;
    }
    let field = [format!("{id}__other"), format!("{id}_other")]
        .iter()
        .find_map(|name| {
            fields
                .iter()
                .position(|f| f.field.id == *name && text_field(&f))
        })?;
    Some(Companion { field, note: false })
}

/// Turns the `requestedSchema` of a form into questions, or says why not.
pub(crate) fn parse_form(
    message: &str,
    schema: Option<&Value>,
    meta: Option<&Value>,
) -> Result<Form, Unshowable> {
    let message = block(message, MAX_MESSAGE);
    let Some(properties) = schema
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
        .filter(|p| !p.is_empty())
    else {
        return refuse("a form with no fields");
    };
    if properties.len() > MAX_FIELDS {
        return refuse("a form with too many fields");
    }
    let required: HashSet<&str> = schema
        .and_then(|s| s.get("required"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let allow_other = meta
        .and_then(|m| m.get("cognition.ai/allowOther"))
        .and_then(Value::as_bool)
        == Some(true);

    let mut parsed = Vec::new();
    for (id, property) in properties {
        if id.len() > MAX_VALUE || id.trim().is_empty() {
            return refuse("a field with no usable name");
        }
        parsed.push(parse_field(id, property)?);
    }
    let mut companions = HashMap::new();
    for field in &parsed {
        if matches!(field.field.kind, QuestionKind::One | QuestionKind::Many)
            && let Some(companion) = companion_of(&field.field.id, &parsed, &required)
        {
            companions.insert(field.field.id.clone(), companion);
        }
    }
    for field in &mut parsed {
        field.field.companion = companions.get(&field.field.id).copied();
    }
    let folded: HashSet<usize> = companions.values().map(|c| c.field).collect();

    let mut questions = Vec::new();
    for (index, field) in parsed.iter().enumerate() {
        if folded.contains(&index) {
            continue;
        }
        let property = field.property;
        let id = field.field.id.as_str();
        let kind = field.field.kind;
        let codex = property.pointer("/_meta/codex").is_some();
        // codex-acp puts the question in the title and its short name below it.
        let (header_key, text_key) = if codex {
            ("description", "title")
        } else {
            ("title", "description")
        };
        let header = text_of(property, header_key).map_or_else(
            || format!("Question {}", questions.len() + 1),
            |header| line(header, MAX_LABEL),
        );
        let text = block(
            text_of(property, text_key).unwrap_or(&message),
            MAX_QUESTION,
        );
        let custom = matches!(kind, QuestionKind::Text | QuestionKind::Number { .. })
            || field.field.companion.is_some()
            || (allow_other && kind == QuestionKind::One && !field.field.boolean);
        let required_here = required.contains(id);
        let (min, max) = if kind == QuestionKind::Many {
            (
                count(property, "minItems").unwrap_or(0),
                count(property, "maxItems").unwrap_or(usize::MAX),
            )
        } else {
            (0, 1)
        };
        if kind == QuestionKind::Many && (max == 0 || min > max || min > field.options.len()) {
            return refuse("a list whose limits can't be met");
        }
        // Words typed here go to the folded field too, so either one marks it.
        let marked = |property: &Value| {
            property.get("format").and_then(Value::as_str) == Some("password")
                || property.pointer("/_meta/codex/isSecret") == Some(&Value::Bool(true))
        };
        let secret = marked(property)
            || field
                .field
                .companion
                .is_some_and(|c| marked(parsed[c.field].property));
        let default = match property.get("default") {
            Some(Value::String(text)) => Some(text.clone()),
            Some(Value::Number(n)) => Some(n.to_string()),
            Some(Value::Bool(yes)) => Some(if *yes { "Yes" } else { "No" }.to_owned()),
            Some(Value::Array(values)) => Some(
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            _ => None,
        }
        .map(|text| line(&text, MAX_LABEL))
        .filter(|text| !text.is_empty() && !secret);
        questions.push(Question {
            id: id.to_owned(),
            header,
            text,
            options: field.options.clone(),
            kind,
            min_selections: if min > 1 { min } else { 0 },
            max_selections: max,
            required: if kind == QuestionKind::Many {
                required_here && min > 0
            } else {
                required_here
            },
            custom,
            secret,
            default,
        });
    }
    Ok(Form {
        message,
        questions,
        fields: parsed.into_iter().map(|p| p.field).collect(),
    })
}

/// The host of a link this client will open, or `None`. `https` anywhere,
/// `http` only on this computer, no sign-in part, no look-alike letters.
fn link_host(url: &str) -> Option<String> {
    if url.len() > MAX_URL
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || unseen(c) || c == '\\')
    {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') || !authority.is_ascii() {
        return None;
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, after) = bracketed.split_once(']')?;
        (format!("[{host}]"), after.strip_prefix(':'))
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host.to_owned(), Some(port)),
            None => (authority.to_owned(), None),
        }
    };
    if port.is_some_and(|p| p.parse::<u16>().is_err()) {
        return None;
    }
    let host = host.to_ascii_lowercase();
    let named = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-._[]:".contains(c));
    let loopback = matches!(host.as_str(), "localhost" | "[::1]")
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback());
    let allowed = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => loopback,
        _ => false,
    };
    (named && allowed).then(|| match port {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// The `params` of an `elicitation/create` request.
pub(crate) fn parse(params: Option<&Value>) -> Result<(String, Elicitation), Unshowable> {
    let Some(params) = params else {
        return refuse("a request with no parameters");
    };
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message = block(message, MAX_MESSAGE);
    match params.get("mode").and_then(Value::as_str) {
        Some("url") => {
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let id = params
                .get("elicitationId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let Some(host) = link_host(url) else {
                return refuse("only https links, or http links on this computer, are opened");
            };
            if id.is_empty() || id.len() > MAX_VALUE {
                return refuse("a link with no usable id");
            }
            Ok((
                message,
                Elicitation::Link(Link {
                    id: id.to_owned(),
                    url: url.to_owned(),
                    host,
                }),
            ))
        }
        Some("form") | None => {
            let form = parse_form(&message, params.get("requestedSchema"), params.get("_meta"))?;
            Ok((message, Elicitation::Form(form)))
        }
        Some(_) => refuse("an unknown kind of request"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(schema: Value) -> Form {
        parse_form("Pick one", Some(&schema), None).expect("a showable form")
    }

    fn answers(list: &[(&str, &[&str], Option<&str>)]) -> Answers {
        list.iter()
            .map(|(id, chosen, text)| {
                (
                    (*id).to_owned(),
                    Answer {
                        chosen: chosen.iter().map(|s| (*s).to_owned()).collect(),
                        text: text.map(str::to_owned),
                    },
                )
            })
            .collect()
    }

    fn content(form: &Form, list: &[(&str, &[&str], Option<&str>)]) -> Option<Value> {
        form.content(&answers(list)).map(Value::Object)
    }

    #[test]
    fn each_kind_of_field_is_asked_and_answered_as_the_schema_types_it() {
        let form = form(json!({"type": "object", "properties": {
            "name": {"type": "string", "title": "Name", "default": "x"},
            "age": {"type": "integer"},
            "ratio": {"type": "number"},
            "ok": {"type": "boolean"},
            "color": {"type": "string", "oneOf": [
                {"const": "r", "title": "Red", "description": "warm"},
                {"const": "g", "title": "Green"}]},
            "tags": {"type": "array", "minItems": 2, "maxItems": 2,
                     "items": {"type": "string", "enum": ["a", "b", "c"]}},
            "pw": {"type": "string", "format": "password", "default": "hunter2"},
        }, "required": ["name", "tags"]}));
        let kinds: Vec<_> = form.questions.iter().map(|q| q.kind).collect();
        use QuestionKind::{Many, Number, One, Text};
        assert_eq!(
            kinds,
            [
                Text,
                Number { integer: true },
                Number { integer: false },
                One,
                One,
                Many,
                Text
            ]
        );
        assert_eq!(form.questions[0].header, "Name");
        assert_eq!(form.questions[1].header, "Question 2");
        assert_eq!(form.questions[0].text, "Pick one");
        assert_eq!(form.questions[0].default.as_deref(), Some("x"));
        assert!(form.questions[0].required && !form.questions[1].required);
        assert!(!form.questions[3].custom && form.questions[0].custom);
        assert!(form.questions[6].secret && form.questions[6].default.is_none());

        let full = content(
            &form,
            &[
                ("name", &[], Some("Ada")),
                ("age", &[], Some(" 36 ")),
                ("ratio", &[], Some("0.5")),
                ("ok", &["false"], None),
                ("color", &["g"], None),
                ("tags", &["a", "c", "a", "zzz"], None),
            ],
        );
        assert_eq!(
            full,
            Some(json!({"name": "Ada", "age": 36, "ratio": 0.5, "ok": false,
                        "color": "g", "tags": ["a", "c"]}))
        );
        // A required question unanswered, a number that is none, too few picks.
        assert_eq!(content(&form, &[("tags", &["a", "b"], None)]), None);
        assert_eq!(
            content(
                &form,
                &[
                    ("name", &[], Some("a")),
                    ("age", &[], Some("1.5")),
                    ("tags", &["a", "b"], None)
                ]
            ),
            None
        );
        assert_eq!(
            content(&form, &[("name", &[], Some("a")), ("tags", &["a"], None)]),
            None
        );
    }

    #[test]
    fn claude_and_codex_own_answer_fields_fold_into_their_question() {
        let claude = form(json!({"type": "object", "properties": {
            "question_0": {"type": "string", "title": "Store",
                           "oneOf": [{"const": "Redis", "title": "Redis"}]},
            "question_0_custom": {"type": "string", "title": "Other"},
            "question_1": {"type": "array", "title": "Targets",
                           "items": {"anyOf": [{"const": "Mac", "title": "Mac"}]}},
            "question_1_custom": {"type": "string", "title": "Other"},
        }}));
        assert_eq!(claude.questions.len(), 2);
        assert!(claude.questions.iter().all(|q| q.custom && !q.required));
        assert_eq!(
            content(
                &claude,
                &[
                    ("question_0", &[], Some("Memcached")),
                    ("question_1", &["Mac"], None)
                ]
            ),
            Some(json!({"question_0_custom": "Memcached", "question_1": ["Mac"]}))
        );

        let codex = form(
            json!({"type": "object", "required": ["pick"], "properties": {
                "pick": {"type": "string", "title": "Which one?", "description": "Choice",
                         "oneOf": [{"const": "A", "title": "A"},
                                   {"const": "None of the above", "title": "None of the above"}],
                         "_meta": {"codex": {"isOther": true, "isSecret": false}}},
                "pick_note": {"type": "string", "title": "Additional answer or note",
                              "_meta": {"codex": {"questionId": "pick", "role": "user_note"}}},
            }}),
        );
        assert_eq!(codex.questions.len(), 1);
        assert_eq!(codex.questions[0].text, "Which one?");
        assert_eq!(codex.questions[0].header, "Choice");
        assert_eq!(
            content(&codex, &[("pick", &[], Some("something else"))]),
            Some(json!({"pick": "None of the above", "pick_note": "something else"}))
        );
    }

    #[test]
    fn t3_other_companion_takes_the_typed_answer_of_an_optional_choice() {
        let form = form(json!({"type": "object", "properties": {
            "db": {"type": "string", "enum": ["pg", "my"]},
            "db_other": {"type": "string"},
        }}));
        assert_eq!(form.questions.len(), 1);
        assert_eq!(
            content(&form, &[("db", &[], Some("sqlite"))]),
            Some(json!({"db_other": "sqlite"}))
        );
        // A skipped optional choice gets no entry.
        assert_eq!(content(&form, &[]), Some(json!({})));
    }

    #[test]
    fn words_with_a_pick_replace_it_where_any_value_is_allowed() {
        let schema = json!({"type": "object", "properties": {
            "db": {"type": "string", "enum": ["pg"]},
            "ok": {"type": "boolean"},
        }});
        let meta = json!({"cognition.ai/allowOther": true});
        let form = parse_form("m", Some(&schema), Some(&meta)).unwrap();
        assert!(form.questions[0].custom);
        assert!(!form.questions[1].custom, "a yes or no takes no words");
        assert_eq!(
            content(&form, &[("db", &["pg"], Some("pg\n\nAttached file"))]),
            Some(json!({"db": "pg\n\nAttached file"}))
        );
        assert_eq!(
            content(&form, &[("db", &["pg"], None)]),
            Some(json!({"db": "pg"}))
        );
    }

    #[test]
    fn a_secret_own_answer_field_makes_its_question_secret() {
        for mark in [
            json!({"type": "string", "format": "password"}),
            json!({"type": "string", "_meta": {"codex": {"isSecret": true}}}),
        ] {
            let form = form(json!({"type": "object", "properties": {
                "key": {"type": "string", "enum": ["stored"]},
                "key_other": mark,
            }}));
            assert_eq!(form.questions.len(), 1);
            assert!(form.questions[0].secret);
        }
    }

    #[test]
    fn what_the_agent_sends_is_cut_and_made_harmless_and_too_much_is_refused() {
        let form = form(json!({"type": "object", "properties": {
            "a": {"type": "string", "title": "He\u{202e}ad\ner",
                  "description": "one\n\u{0}two\u{2066}",
                  "oneOf": [{"const": "x\u{202e}", "title": "X\u{202e}"},
                            {"const": "y", "title": "X"}]},
        }}));
        let q = &form.questions[0];
        assert_eq!(q.header, "Head er");
        assert_eq!(q.text, "one\ntwo");
        // The value goes back as it came; the labels read apart.
        assert_eq!(q.options[0].label, "X");
        assert_eq!(q.options[0].value, "x\u{202e}");
        assert_eq!(q.options[1].label, "\"y\"");

        for schema in [
            json!({"type": "object", "properties": {}}),
            json!({"type": "object"}),
            json!({"type": "object", "properties": {"a": {"type": "object"}}}),
            json!({"type": "object", "properties": {"a": {"type": "string", "enum": []}}}),
            json!({"type": "object", "properties": {"a": {"type": "array", "maxItems": 0,
                    "items": {"type": "string", "enum": ["x"]}}}}),
            json!({"type": "object", "properties": (0..33).map(|n|
                (n.to_string(), json!({"type": "string"}))).collect::<Map<_, _>>()}),
            json!({"type": "object", "properties": {"a": {"type": "string",
                    "enum": (0..65).map(|n| n.to_string()).collect::<Vec<_>>()}}}),
        ] {
            assert!(parse_form("m", Some(&schema), None).is_err(), "{schema}");
        }
    }

    #[test]
    fn only_safe_links_are_taken_and_their_host_is_shown() {
        for (url, host) in [
            ("https://Example.com/a?b=c", "example.com"),
            ("https://example.com:8443/x", "example.com:8443"),
            ("http://localhost:3000/cb", "localhost:3000"),
            ("http://127.0.0.1/cb", "127.0.0.1"),
            ("http://[::1]:9/", "[::1]:9"),
        ] {
            assert_eq!(link_host(url).as_deref(), Some(host), "{url}");
        }
        for url in [
            "http://example.com",
            "http://localhost.evil.com",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://good.com@evil.com/",
            "https://evil.com\\@good.com/",
            "https://аpple.com/",
            "https://exa mple.com/",
            "https://",
            "https://a.com:99999/",
        ] {
            assert_eq!(link_host(url), None, "{url}");
        }
    }
}
