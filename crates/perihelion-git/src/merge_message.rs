//! "Remove agent credits when merging": the host's default merge message without the lines
//! that credit an agent. Human co-authors and existing commits stay as they are.

use std::path::Path;

use serde_json::Value;

use crate::Result;
use crate::pr::{PrHost, opt_str, parse_json};
use crate::pr_actions::{Live, PrAction};
use crate::pr_detail::{MergeMethod, RepoId, read_cli};

const AGENT_EMAILS: [&str; 7] = [
    "noreply@anthropic.com",
    "claude@anthropic.com",
    "noreply@openai.com",
    "codex@openai.com",
    "cursoragent@cursor.com",
    "copilot@github.com",
    "noreply@github.com",
];

const AGENT_NAMES: [&str; 9] = [
    "claude",
    "claude code",
    "codex",
    "cursor",
    "github copilot",
    "copilot",
    "opencode",
    "grok",
    "antigravity",
];

/// Where an agent's "Generated with" line links to.
const AGENT_SITES: [&str; 10] = [
    "claude.ai",
    "claude.com",
    "www.anthropic.com",
    "chatgpt.com",
    "openai.com",
    "cursor.com",
    "github.com",
    "opencode.ai",
    "x.ai",
    "antigravity.google",
];

const GITHUB_MESSAGE: &str = "query($owner: String!, $name: String!, $number: Int!, \
    $method: PullRequestMergeMethod!) { repository(owner: $owner, name: $name) { \
    pullRequest(number: $number) { isMergeQueueEnabled viewerMergeBodyText(mergeType: $method) } } }";

const GITLAB_MESSAGES: &str = "query($fullPath: ID!, $iid: String!) { project(fullPath: \
    $fullPath) { mergeRequest(iid: $iid) { title squashOnMerge defaultMergeCommitMessage \
    defaultSquashCommitMessage } } }";

/// Puts the cleaned message into `live` when `action` merges with a message that credits an
/// agent. A rebase writes no message.
pub(crate) fn read(
    dir: &Path,
    repo: &RepoId,
    number: u64,
    action: &PrAction,
    live: &mut Live,
) -> Result<()> {
    let (PrAction::Merge { method, .. } | PrAction::EnableAutoMerge { method, .. }) = action else {
        return Ok(());
    };
    let method_name = match method {
        MergeMethod::Merge => "MERGE",
        MergeMethod::Squash => "SQUASH",
        MergeMethod::Rebase | MergeMethod::FastForward => return Ok(()),
    };
    let graphql = |query: &str, variables: &[&str]| {
        let query = format!("query={query}");
        let (program, mut args) = if repo.host == PrHost::GitHub {
            (
                "gh",
                vec!["api", "--hostname", &repo.domain, "graphql", "-f", &query],
            )
        } else {
            (
                "glab",
                vec!["api", "graphql", "--hostname", &repo.domain, "-f", &query],
            )
        };
        args.extend_from_slice(variables);
        parse_json(&read_cli(dir, program, &args, number)?)
    };
    if repo.host == PrHost::GitHub {
        let (owner, name) = repo.path.split_once('/').unwrap_or_default();
        let answer = graphql(
            GITHUB_MESSAGE,
            &[
                "-f",
                &format!("owner={owner}"),
                "-f",
                &format!("name={name}"),
                "-F",
                &format!("number={number}"),
                "-f",
                &format!("method={method_name}"),
            ],
        )?;
        github(&answer, live);
    } else {
        let answer = graphql(
            GITLAB_MESSAGES,
            &[
                "-f",
                &format!("fullPath={}", repo.path),
                "-f",
                &format!("iid={number}"),
            ],
        )?;
        gitlab(&answer, *method, live);
    }
    Ok(())
}

fn github(answer: &Value, live: &mut Live) {
    let pr = &answer["data"]["repository"]["pullRequest"];
    // GitHub's merge queue writes its own message and ignores this one.
    if pr["isMergeQueueEnabled"].as_bool() == Some(true) {
        return;
    }
    let body = opt_str(pr, "viewerMergeBodyText");
    let cleaned = remove_agent_credits(&body);
    live.message = (cleaned != body).then_some(cleaned);
}

fn gitlab(answer: &Value, method: MergeMethod, live: &mut Live) {
    let mr = &answer["data"]["project"]["mergeRequest"];
    let changed = |key: &str| {
        let message = opt_str(mr, key);
        let cleaned = remove_agent_credits(&message);
        if cleaned == message {
            return None;
        }
        // `glab` drops an empty message, which would bring the credits back.
        Some(if cleaned.trim().is_empty() {
            opt_str(mr, "title")
        } else {
            cleaned
        })
    };
    live.message = changed("defaultMergeCommitMessage");
    if method == MergeMethod::Squash || mr["squashOnMerge"].as_bool() == Some(true) {
        live.squash_message = changed("defaultSquashCommitMessage");
    }
}

fn is_agent_author(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let Some(author) = lower
        .strip_prefix("co-authored-by:")
        .and_then(|rest| rest.strip_suffix('>'))
    else {
        return false;
    };
    let Some((name, email)) = author.rsplit_once('<') else {
        return false;
    };
    // GitHub writes Copilot's trailer with its bot account's numbered noreply address.
    let bot = email
        .strip_suffix("+copilot@users.noreply.github.com")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()));
    // GitHub's plain noreply address is also used by people, so it needs Copilot's name.
    bot || (AGENT_EMAILS.contains(&email)
        && (email != "noreply@github.com" || matches!(name.trim(), "copilot" | "github copilot")))
}

/// `line` with each Markdown link to an agent's site replaced by its text.
fn unlink(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some((before, after)) = rest.split_once("](https://") {
        let link = before
            .rsplit_once('[')
            .filter(|(_, text)| !text.is_empty() && !text.contains(']'))
            .zip(after.split_once(')'))
            .filter(|(_, (url, _))| {
                let site = url.split('/').next().unwrap_or_default();
                !url.contains(['[', ' ', '\t'])
                    && AGENT_SITES.contains(&site.to_ascii_lowercase().as_str())
            });
        match link {
            Some(((head, text), (_, tail))) => {
                out.push_str(head);
                out.push_str(text);
                rest = tail;
            }
            None => {
                out.push_str(before);
                out.push_str("](https://");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn is_generated_by_agent(line: &str) -> bool {
    let lower = unlink(line).to_ascii_lowercase();
    let lower = lower
        .strip_prefix('🤖')
        .map_or(lower.as_str(), str::trim_start);
    let Some(by) = lower.strip_prefix("generated ") else {
        return false;
    };
    let by = by.trim_start();
    let Some(name) = by.strip_prefix("with ").or_else(|| by.strip_prefix("by ")) else {
        return false;
    };
    let name = name.trim_start();
    let name = name.strip_suffix(['.', '!']).unwrap_or(name);
    AGENT_NAMES.contains(&name)
}

/// The fence a line opens or closes: its character, its length and what follows it.
fn fence_of(line: &str) -> Option<(char, usize, &str)> {
    let marks = line.trim_start_matches(' ');
    let first = marks.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let rest = marks.trim_start_matches(first);
    let length = marks.len() - rest.len();
    (length >= 3).then_some((first, length, rest))
}

/// `message` without agent co-author and "generated by" lines. Code blocks are left alone,
/// and a message without such a line comes back unchanged.
pub(crate) fn remove_agent_credits(message: &str) -> String {
    let mut fence: Option<(char, usize)> = None;
    let mut removed = false;
    let mut kept = String::new();
    for raw in message.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let code = line.starts_with("    ") || line.starts_with('\t');
        if !code && let Some((mark, length, rest)) = fence_of(line) {
            match fence {
                None if mark == '~' || !rest.contains('`') => fence = Some((mark, length)),
                Some((open, least))
                    if mark == open && length >= least && rest.trim().is_empty() =>
                {
                    fence = None;
                }
                _ => {}
            }
        } else if !code && fence.is_none() {
            let text = line.trim();
            let text = text
                .strip_prefix(['-', '*'])
                .filter(|rest| rest.starts_with(char::is_whitespace))
                .map_or(text, str::trim_start);
            if is_agent_author(text) || is_generated_by_agent(text) {
                removed = true;
                continue;
            }
        }
        kept.push_str(raw);
    }
    if !removed {
        return message.to_owned();
    }
    // Blank lines that only separated the trailers go with them.
    kept.trim_end_matches([' ', '\t', '\r', '\n']).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agent_credits_go_and_people_stay() {
        let message = "Fix it\n\n🤖 Generated with [Claude Code](https://claude.com/claude-code)\n\n\
                       Co-Authored-By: Claude Sonnet <noreply@anthropic.com>\n\
                       Co-authored-by: Ada <ada@example.com>\n\
                       Co-authored-by: Sam <noreply@github.com>\n\
                       - Co-authored-by: Copilot <12+Copilot@users.noreply.github.com>\n";
        assert_eq!(
            remove_agent_credits(message),
            "Fix it\n\n\nCo-authored-by: Ada <ada@example.com>\n\
             Co-authored-by: Sam <noreply@github.com>"
        );
        let quoted =
            "```\nCo-Authored-By: x <noreply@anthropic.com>\n```\n\n    Generated by Codex\n";
        assert_eq!(remove_agent_credits(quoted), quoted);
        assert_eq!(
            remove_agent_credits("Generated with [docs](https://example.com)\n"),
            "Generated with [docs](https://example.com)\n"
        );
    }

    #[test]
    fn only_a_message_with_credits_is_replaced() {
        let credit = "Co-Authored-By: Codex <codex@openai.com>";
        let answer = |body: &str, queue: bool| {
            json!({"data": {"repository": {"pullRequest":
                {"isMergeQueueEnabled": queue, "viewerMergeBodyText": body}}}})
        };
        let mut live = Live::default();
        github(&answer(&format!("Body\n\n{credit}"), false), &mut live);
        assert_eq!(live.message.as_deref(), Some("Body"));
        github(&answer("Body", false), &mut live);
        assert_eq!(live.message, None);
        github(&answer(credit, true), &mut live);
        assert_eq!(live.message, None);

        let mr = json!({"data": {"project": {"mergeRequest": {
            "title": "Title", "squashOnMerge": false,
            "defaultMergeCommitMessage": "Merge", "defaultSquashCommitMessage": credit,
        }}}});
        gitlab(&mr, MergeMethod::Merge, &mut live);
        assert_eq!((&live.message, &live.squash_message), (&None, &None));
        gitlab(&mr, MergeMethod::Squash, &mut live);
        assert_eq!(live.squash_message.as_deref(), Some("Title"));
    }
}
