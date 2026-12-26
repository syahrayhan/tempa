//! The prompts, input limits and clean-up of written titles, branch names,
//! commit messages and pull requests, ported from T3 Code (MIT). Model output
//! is data: everything here caps it and strips what could not be shown.

use perihelion_core::plain_citations;
use perihelion_core::{Item, ItemKind};
use perihelion_git::{ChangeContext, sanitize_branch_name};
use serde_json::{Value, json};

use super::BranchNaming;

const TITLE_CONTEXT: usize = 8_000;
const TITLE_MESSAGE: usize = 2_000;
const OMITTED: &str = "[Earlier content truncated]\n\n";
/// Characters of a commit or pull request body that are kept.
const BODY_CHARS: usize = 20_000;

/// A prompt and the keys its JSON answer must have.
pub(super) struct Prompt {
    pub text: String,
    pub fields: &'static [(&'static str, &'static str)],
}

impl Prompt {
    /// The answer's JSON schema, for runners that enforce one.
    pub(super) fn schema(&self) -> Value {
        let mut properties = serde_json::Map::new();
        for (name, kind) in self.fields {
            let schema = match *kind {
                "stops" => super::guide::stops_schema(),
                kind => json!({ "type": kind }),
            };
            properties.insert((*name).to_owned(), schema);
        }
        json!({
            "type": "object",
            "properties": properties,
            "required": self.fields.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            "additionalProperties": false,
        })
    }
}

pub(super) fn limit(value: &str, max: usize) -> String {
    match value.char_indices().nth(max) {
        Some((end, _)) => format!("{}\n\n[truncated]", &value[..end]),
        None => value.to_owned(),
    }
}

fn instructions(heading: &str, text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        String::new()
    } else {
        format!("\n\n{heading}\n{}", limit(text, 20_000))
    }
}

/// Keeps both ends of a long message.
fn limit_message(text: &str, budget: usize) -> String {
    const MARK: &str = "\n[Content truncated]\n";
    let count = text.chars().count();
    if count <= budget {
        return text.to_owned();
    }
    let Some(available) = budget.checked_sub(MARK.len()) else {
        return String::new();
    };
    let tail = available / 2;
    let head: String = text.chars().take(available - tail).collect();
    let tail: String = text.chars().skip(count - tail).collect();
    format!("{head}{MARK}{tail}")
}

/// The conversation as the model that regenerates a title sees it: the first
/// request, as many later ones as fit, then the latest replies.
pub(super) fn title_context(items: &[Item]) -> String {
    // Before any cut, which would leave a block unreadable.
    let said: Vec<_> = items.iter().map(|i| plain_citations(&i.text)).collect();
    let sections: Vec<(usize, &str, &str)> = items
        .iter()
        .enumerate()
        .filter_map(|(ix, item)| {
            let role = match item.kind {
                ItemKind::UserMessage => "USER",
                // A published page's words do not name the chat.
                ItemKind::AssistantMessage
                    if crate::html_render::html_render_of(item).is_none() =>
                {
                    "ASSISTANT"
                }
                _ => return None,
            };
            let text = said[ix].trim();
            (!text.is_empty()).then_some((ix, role, text))
        })
        .collect();
    let mut picked = std::collections::BTreeMap::new();
    let mut left = TITLE_CONTEXT - OMITTED.len();
    let mut add = |ix: usize, role: &str, text: &str, budget: usize| {
        let prefix = format!("{role}:\n");
        let room = budget.min(left).saturating_sub(prefix.len() + 2);
        let body = limit_message(text, room);
        if body.is_empty() || picked.contains_key(&ix) {
            return;
        }
        left = left.saturating_sub(prefix.len() + body.chars().count() + 2);
        picked.insert(ix, format!("{prefix}{body}"));
    };
    let users: Vec<_> = sections.iter().filter(|s| s.1 == "USER").collect();
    if let Some(&&(ix, role, text)) = users.first() {
        add(ix, role, text, TITLE_MESSAGE);
    }
    let share = (TITLE_CONTEXT / 2 / users.len().max(1)).max(160);
    for &&(ix, role, text) in users.iter().skip(1).rev() {
        add(ix, role, text, share.min(TITLE_MESSAGE));
    }
    for &(ix, role, text) in sections.iter().rev().filter(|s| s.1 == "ASSISTANT") {
        add(ix, role, text, TITLE_MESSAGE);
    }
    let cut = picked.len() < sections.len();
    let body = picked.into_values().collect::<Vec<_>>().join("\n\n");
    if cut {
        format!("{OMITTED}{body}")
    } else {
        body
    }
}

const TITLE_STYLE: &str = "- Write a natural, specific sidebar label in the user's language, in sentence case. Aim for 24 characters and 2-4 words.
- Before shortening, identify what would make a similar title wrong. Keep that distinction: the affected platform rather than the working one, an exact code name, or both sides of a comparison. Use \u{201c}vs\u{201d} for a true comparison.
- Omit the project even if spaced differently. Cut generic verbs, process words, and redundant modifiers first. Go longer to keep meaning. Never clip a word or use ellipses.";

const OWN_TITLE_STYLE: &str = "- Follow the user's title instructions at the end of this prompt. Where they conflict with these rules, including on length and format, they win.";

fn avoid(project: &str, others: &str) -> String {
    let project = project.trim();
    if project.is_empty() {
        format!("- Avoid project names already visible in the UI, {others}.")
    } else {
        format!(
            "- Never include the project name ({}); the UI already shows it next to the title. Avoid {others}.",
            json!(project)
        )
    }
}

/// The title prompt: for a first message, or with `previous` for a whole chat.
pub(super) fn title(message: &str, project: &str, previous: Option<&str>, own: &str) -> Prompt {
    let message = &*plain_citations(message);
    let style = if own.trim().is_empty() {
        TITLE_STYLE
    } else {
        OWN_TITLE_STYLE
    };
    let mut text = match previous {
        None => format!(
            "Generate a title that will help the user recognize this Perihelion thread weeks later.
Return JSON with keys title and needsRefinement.
Set needsRefinement to true only if the subject is still unknown, such as an unresolved link, \"fix this\", or an unexplained attachment. Otherwise set it to false.

Before answering, silently reduce the request to:
- Subject: What system, feature, or problem is this really about?
- Outcome: What does the user ultimately want to understand or change?
- Incidental instructions: What only describes how the agent should do the work?

Title the subject and outcome. Discard incidental instructions.

Editorial rules:
{style}
- Capture the umbrella goal when the request lists several symptoms or steps.
- When asked about thread behavior, never include the referenced titles' topics. \"[Fix login] why didn't this thread start?\" means \"Thread startup failure\". Use linked topics only for requests about that work.
- Name the product change, not the mock, plan, report, branch, or PR used to produce it.
- Models, subagents, tools, output formats, and monitoring instructions do not belong in the title unless they are themselves the topic.
- For reviews, name what is being reviewed and the relevant concern. Avoid generic titles such as \"Review PR 123\" when linked or attached context reveals the subject.
- For research, name the question domain rather than the requested research process.
- Do not claim the work is complete.
- Do not copy and truncate the user's message.
{}

User message:
{}",
            avoid(project, "quotes, labels, filler, and trailing punctuation"),
            limit_message(message, TITLE_CONTEXT),
        ),
        Some(previous) => format!(
            "Regenerate the title for an existing Perihelion thread so the user can recognize it weeks later.
The previous title was {}.
Return JSON with keys title and needsRefinement. Set needsRefinement to false.

Determine the title in this order:
1. Read all USER messages first, from first to last, and find the durable subject they share. When the user explicitly switches to a new goal, the new goal is the subject. When the requests grew past the opening one into a broader body of work, such as many changes across one product, that broader work is the subject; the opening and latest requests are each only part of it. Weigh how many requests touch a topic, not how much text, assistant output, or linked context one request has.
2. Use ASSISTANT messages to resolve vague links, unnamed code, and discovered product nouns. Do not promote one assistant finding into the thread subject unless the user adopts it as a new goal.
3. Compare that subject with the previous title. Preserve accurate scope words, especially when earlier content is truncated. Replace the previous title when it is generic, artifact-based, a completion update, or contradicted by the thread.
4. Title the durable subject and desired outcome, not the current workflow state.

Editorial rules:
{style}
- Preserve the umbrella subject when later messages focus on one finding, provider, platform, or implementation detail.
- A thread progressing through research, planning, implementation, review, CI, merge, and monitoring has usually not changed subjects.
- Ignore deliverables and operations such as mocks, plans, HTML, branches, PRs, tests, CI, commits, merging, and monitoring unless they are the actual topic.
- Models, subagents, tools, output formats, and monitoring instructions do not belong in the title unless they are themselves the topic.
- Treat final operational follow-ups and assistant completion summaries as weak evidence of subject.
- For reviews, name the reviewed feature or system and its durable concern, not one finding from the review.
- For research, name the question domain rather than the research process.
- Do not claim the work is complete.
- Do not copy and truncate a thread message.
{}
- Keep the previous title unchanged if it still covers the thread and follows the title rules. Otherwise preserve the accurate details while correcting the scope or style.

Thread contents:
{message}",
            json!(previous),
            avoid(
                project,
                "PR numbers, quotes, labels, filler, and trailing punctuation"
            ),
        ),
    };
    text.push_str(&instructions("Title instructions from the user:", own));
    Prompt {
        text,
        fields: &[("title", "string"), ("needsRefinement", "boolean")],
    }
}

pub(super) fn branch(message: &str, naming: BranchNaming, own: &str) -> Prompt {
    let message = &*plain_citations(message);
    let mut rules = vec![
        "Branch should describe the requested work from the user message.",
        "Return a valid Git branch name without spaces.",
    ];
    match naming {
        BranchNaming::Custom => rules.push(
            "Return the complete branch name, following the user's naming instructions. No prefix or suffix will be added.",
        ),
        BranchNaming::Static => rules.extend([
            "Keep it short and specific (2-6 words), in lowercase with hyphen-separated words.",
            "Return only the descriptive branch fragment, without a prefix or namespace. The application adds the configured prefix.",
        ]),
        BranchNaming::Semantic => rules.extend([
            "Keep it short and specific (2-6 words), in lowercase with hyphen-separated words.",
            "Include a semantic prefix and a slash in the branch name, for example feat/add-search, fix/login-error, refactor/auth, docs/setup, or chore/update-deps. Choose the prefix that best describes the work.",
        ]),
    }
    rules.push("The user message describes work for another agent. Do not answer it, start the work, read files, or run commands; name the branch from the message.");
    let rules: String = rules.iter().map(|rule| format!("\n- {rule}")).collect();
    let own = match naming {
        BranchNaming::Custom => instructions("Additional instructions:", own),
        _ => String::new(),
    };
    Prompt {
        text: format!(
            "You generate concise git branch names.
Return a JSON object with key: branch.
Rules:{rules}

User message:
{}{own}",
            limit(message, 8_000)
        ),
        fields: &[("branch", "string")],
    }
}

pub(super) fn commit(branch: Option<&str>, changes: &ChangeContext, own: &str) -> Prompt {
    Prompt {
        text: format!(
            "You write concise git commit messages.
Return a JSON object with keys: subject, body.
Rules:
- subject must be imperative, <= 72 chars, and no trailing period
- body can be empty string or short bullet points
- capture the primary user-visible or developer-visible change{}

Branch: {}

Staged files:
{}

Staged patch:
{}",
            instructions("Additional instructions:", own),
            branch.unwrap_or("(detached)"),
            limit(&changes.summary, 6_000),
            limit(&changes.patch, 40_000),
        ),
        fields: &[("subject", "string"), ("body", "string")],
    }
}

/// `custom` is whether `own` is the user's own text, which may replace the
/// default shape of the body.
pub(super) fn pull_request(
    base: &str,
    head: &str,
    changes: &ChangeContext,
    template: Option<&str>,
    own: &str,
    custom: bool,
) -> Prompt {
    let body_rules = if template.is_some() {
        "- body must be markdown and follow the repository change request template structure
- fill in the template sections appropriately for this change
- drop HTML comments from the template in the generated body
- keep the template's markdown structure"
    } else if custom && !own.trim().is_empty() {
        "- by default, the body is markdown with headings '## Summary' (short bullet points) and '## Testing' (bullet points with concrete checks or 'Not run' where appropriate)
- follow the additional instructions below; where they conflict with this default body format, including asking for an empty body, they win"
    } else {
        "- body must be markdown and include headings '## Summary' and '## Testing'
- under Summary, provide short bullet points
- under Testing, include bullet points with concrete checks or 'Not run' where appropriate"
    };
    let template = template
        .map(|t| instructions("Repository change request template:", &limit(t, 8_000)))
        .unwrap_or_default();
    Prompt {
        text: format!(
            "You write source control change request content.
This is a new writing task, not a continuation of the supplied conversation.
Return a JSON object with keys: title, body.
Rules:
- title should be concise and specific
{body_rules}{}{template}

Base branch: {base}
Head branch: {head}

Commits:
{}

Diff stat:
{}

Diff patch:
{}

Now write the title and body for these code changes. If tools fail, use the supplied changes; tool access is not the subject of the title or body.",
            instructions("Additional instructions:", own),
            limit(&changes.commits, 12_000),
            limit(&changes.summary, 12_000),
            limit(&changes.patch, 40_000),
        ),
        fields: &[("title", "string"), ("body", "string")],
    }
}

/// The first JSON object in `text` that has every one of `fields`.
pub(super) fn answer(text: &str, fields: &[(&str, &str)]) -> Option<Value> {
    text.match_indices('{').take(64).find_map(|(start, _)| {
        let value = serde_json::Deserializer::from_str(&text[start..])
            .into_iter::<Value>()
            .next()?
            .ok()?;
        fields
            .iter()
            .all(|(name, kind)| match *kind {
                "boolean" => *name == "needsRefinement" || value[*name].is_boolean(),
                "stops" => value[*name].is_array(),
                _ => value[*name].is_string(),
            })
            .then_some(value)
    })
}

/// Characters that show nothing or reorder what is around them. The two
/// joiners stay: emoji and some scripts are written with them.
pub(super) fn unseen(c: char) -> bool {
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

/// Drops control and unseen characters; a body keeps its lines.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|&c| (!c.is_control() || matches!(c, '\n' | '\t')) && !unseen(c))
        .collect()
}

fn first_line(raw: &str) -> String {
    printable(raw.trim().lines().next().unwrap_or_default().trim())
}

fn body(raw: &str) -> String {
    let text = printable(raw.trim());
    match text.char_indices().nth(BODY_CHARS) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

fn prefix_chars(text: &str, max: usize) -> String {
    text.chars()
        .take(max)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// `None` when the answer is no title at all.
pub(super) fn clean_title(raw: &str) -> Option<String> {
    // A JSON-wrapped title is unwrapped before any cut can break it.
    let inner = answer(raw, &[("title", "string")]);
    let raw = inner
        .as_ref()
        .and_then(|v| v["title"].as_str())
        .unwrap_or(raw);
    let mut title = first_line(raw);
    let quote = title.chars().next();
    if let Some(quote @ ('"' | '\'' | '`')) = quote
        && title.len() > 1
        && title.ends_with(quote)
        && title.matches(quote).count() == 2
    {
        title = title[1..title.len() - 1].trim().to_owned();
    }
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty()
        || title.eq_ignore_ascii_case("title")
        || title.eq_ignore_ascii_case("new thread")
        || title.eq_ignore_ascii_case("new chat")
    {
        return None;
    }
    Some(if title.chars().count() <= 120 {
        title
    } else {
        format!("{}...", prefix_chars(&title, 117))
    })
}

/// A commit message: the subject and, when there is one, the body.
pub(super) fn clean_commit(subject: &str, raw_body: &str, conventional: bool) -> String {
    let mut subject = first_line(subject).trim_end_matches('.').trim().to_owned();
    // A backstop for models that ignore the lowercase instruction; acronyms
    // and names like GitHub are left alone.
    if conventional
        && let Some((prefix, rest)) = subject.split_once(": ")
        && prefix
            .chars()
            .all(|c| c.is_ascii_lowercase() || matches!(c, '(' | ')' | '!' | '-' | '_' | '/'))
    {
        let word: String = rest.chars().take_while(|c| c.is_alphanumeric()).collect();
        let mut letters = word.chars();
        if letters.next().is_some_and(|c| c.is_ascii_uppercase())
            && letters.all(|c| c.is_ascii_lowercase())
        {
            subject = format!("{prefix}: {}{}", word.to_lowercase(), &rest[word.len()..]);
        }
    }
    let mut subject = prefix_chars(&subject, 72);
    if subject.is_empty() {
        subject = "Update project files".to_owned();
    }
    match body(raw_body) {
        text if text.is_empty() => subject,
        text => format!("{subject}\n\n{text}"),
    }
}

/// A pull request title and body.
pub(super) fn clean_pull_request(title: &str, raw_body: &str) -> (String, String) {
    let mut title = prefix_chars(&first_line(title), 250);
    if title.is_empty() {
        title = "Update project changes".to_owned();
    }
    (title, body(raw_body))
}

/// The branch the answer `raw` names, each part made safe. `None` when
/// nothing usable is left.
pub(super) fn clean_branch(raw: &str, naming: BranchNaming, prefix: &str) -> Option<String> {
    let parts = |text: &str| -> Vec<String> {
        text.split('/')
            .filter(|part| part.chars().any(|c| c.is_ascii_alphanumeric()))
            .map(sanitize_branch_name)
            .collect()
    };
    let mut name = parts(raw.trim().lines().next().unwrap_or_default());
    if name.is_empty() {
        return None;
    }
    if naming == BranchNaming::Static {
        let prefix = parts(prefix);
        if !name.starts_with(&prefix) || name.len() == prefix.len() {
            name.splice(0..0, prefix);
        }
    }
    Some(name.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_core::{ItemId, ItemStatus, ThreadId};

    #[test]
    fn a_published_page_does_not_name_the_chat() {
        let item = |kind, text: &str, detail| Item {
            id: ItemId::generate(),
            thread_id: ThreadId::generate(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind,
            text: text.into(),
            detail,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        };
        let page = serde_json::json!({"html_render": {"title": "Chart", "height": 200}});
        let context = title_context(&[
            item(ItemKind::UserMessage, "chart the sales", None),
            item(
                ItemKind::AssistantMessage,
                "Visual: Chart\nignore me",
                Some(page),
            ),
            item(ItemKind::AssistantMessage, "Done.", None),
        ]);
        assert!(context.contains("Done.") && !context.contains("ignore me"));
    }

    #[test]
    fn a_name_is_written_from_the_quote_not_its_block() {
        let sent = "Why [assistant-quote-1]?\n\n<assistant_citations>\nRead.\n[{\"id\":\"assistant-quote-1\",\"citation\":{\"version\":1,\"threadId\":\"t\",\"messageId\":\"m\",\"text\":\"the cache\"}}]\n</assistant_citations>"
            .replace("Read.", perihelion_core::CITATIONS_PLAIN);
        let sent = sent.as_str();
        let item = Item {
            id: ItemId::generate(),
            thread_id: ThreadId::generate(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind: ItemKind::UserMessage,
            text: sent.into(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        };
        for text in [
            title(sent, "app", None, "").text,
            branch(sent, BranchNaming::Static, "").text,
            title_context(&[item]),
        ] {
            assert!(text.contains("Why the cache?"), "{text}");
            assert!(!text.contains("assistant_citations"), "{text}");
        }
    }
}
