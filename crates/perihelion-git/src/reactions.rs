//! Emoji reactions on an issue or pull request and its comments, on GitHub and GitLab
//! through their GraphQL APIs, and which of those comments the reader may edit.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use crate::git::absolute;
use crate::pr::{PrHost, parse_json};
use crate::pr_actions::CliCall;
use crate::pr_detail::{RepoId, read_cli};
use crate::{Error, Result};

/// The reactions T3 Code offers, in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reaction {
    ThumbsUp,
    ThumbsDown,
    Laugh,
    Hooray,
    Confused,
    Heart,
    Rocket,
    Eyes,
}

/// Emoji, what it is called, GitHub's content and GitLab's award name.
const NAMES: [(Reaction, &str, &str, &str, &str); 8] = [
    (
        Reaction::ThumbsUp,
        "\u{1f44d}",
        "thumbs up",
        "THUMBS_UP",
        "thumbsup",
    ),
    (
        Reaction::ThumbsDown,
        "\u{1f44e}",
        "thumbs down",
        "THUMBS_DOWN",
        "thumbsdown",
    ),
    (Reaction::Laugh, "\u{1f604}", "laugh", "LAUGH", "laughing"),
    (Reaction::Hooray, "\u{1f389}", "hooray", "HOORAY", "tada"),
    (
        Reaction::Confused,
        "\u{1f615}",
        "confused",
        "CONFUSED",
        "confused",
    ),
    (
        Reaction::Heart,
        "\u{2764}\u{fe0f}",
        "heart",
        "HEART",
        "heart",
    ),
    (Reaction::Rocket, "\u{1f680}", "rocket", "ROCKET", "rocket"),
    (Reaction::Eyes, "\u{1f440}", "eyes", "EYES", "eyes"),
];

impl Reaction {
    pub const ALL: [Self; 8] = [
        Self::ThumbsUp,
        Self::ThumbsDown,
        Self::Laugh,
        Self::Hooray,
        Self::Confused,
        Self::Heart,
        Self::Rocket,
        Self::Eyes,
    ];

    fn row(self) -> (Self, &'static str, &'static str, &'static str, &'static str) {
        NAMES[self as usize]
    }

    #[must_use]
    pub fn emoji(self) -> &'static str {
        self.row().1
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        self.row().2
    }

    fn github(self) -> &'static str {
        self.row().3
    }

    fn gitlab(self) -> &'static str {
        self.row().4
    }
}

/// How many left one reaction, and whether the reader is one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReactionCount {
    pub content: Reaction,
    pub count: u64,
    pub mine: bool,
}

/// What can be reacted to: the issue or one of its comments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reactable {
    /// The host's id, passed back to [`set_reaction`].
    pub id: String,
    pub reactions: Vec<ReactionCount>,
    /// It is the reader's own and they may change its text. Read for pull request comments only.
    pub editable: bool,
}

/// The reactions of an issue or pull request (`issue`) and of its comments, those by the
/// comment's id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueReactions {
    pub issue: Reactable,
    pub comments: BTreeMap<String, Reactable>,
}

const GITHUB_READ: &str = "query($owner: String!, $name: String!, $number: Int!) { \
    repository(owner: $owner, name: $name) { issue(number: $number) { \
    id reactionGroups { content viewerHasReacted reactors { totalCount } } \
    comments(first: 100) { nodes { id reactionGroups { content viewerHasReacted reactors { totalCount } } } } } } }";

const GITLAB_READ: &str = "query($fullPath: ID!, $iid: String!, $after: String) { currentUser { username } \
    project(fullPath: $fullPath) { issue(iid: $iid) { id \
    awardEmoji { nodes { name user { username } } } \
    notes(first: 100, after: $after) { pageInfo { hasNextPage endCursor } \
    nodes { id awardEmoji { nodes { name user { username } } } } } } } }";

/// The groups asked of each subject, spelled out for the pull request's query.
macro_rules! groups {
    () => {
        "reactionGroups { content viewerHasReacted reactors { totalCount } }"
    };
}

const GITHUB_PR_READ: &str = concat!(
    "query($owner: String!, $name: String!, $number: Int!) { \
    repository(owner: $owner, name: $name) { pullRequest(number: $number) { id ",
    groups!(),
    " comments(last: 100) { nodes { id viewerCanUpdate viewerDidAuthor ",
    groups!(),
    " } } reviews(last: 100) { nodes { id ",
    groups!(),
    " } } reviewThreads(first: 100) { nodes { comments(first: 50) { nodes { id viewerCanUpdate viewerDidAuthor ",
    groups!(),
    " } } } } } } }"
);

const GITLAB_PR_READ: &str = "query($fullPath: ID!, $iid: String!, $after: String) { currentUser { username } \
    project(fullPath: $fullPath) { mergeRequest(iid: $iid) { id \
    awardEmoji { nodes { name user { username } } } \
    notes(first: 100, after: $after) { pageInfo { hasNextPage endCursor } \
    nodes { id author { username } awardEmoji { nodes { name user { username } } } } } } } }";

/// Where the answer holds what was asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Subject {
    Issue,
    PullRequest,
}

impl Subject {
    fn field(self, host: PrHost) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::PullRequest if host == PrHost::GitLab => "mergeRequest",
            Self::PullRequest => "pullRequest",
        }
    }
}

/// shortcut: 1,000 notes of one GitLab issue; raise it if a busier one turns up.
const PAGES: usize = 10;

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value["nodes"].as_array().into_iter().flatten()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn github_reactable(subject: &Value) -> Reactable {
    let groups = subject["reactionGroups"].as_array().into_iter().flatten();
    Reactable {
        id: text(&subject["id"]).to_owned(),
        reactions: groups
            .filter_map(|group| {
                let (content, ..) = NAMES.iter().find(|row| group["content"] == row.3)?;
                let count = group["reactors"]["totalCount"].as_u64()?;
                (count > 0).then_some(ReactionCount {
                    content: *content,
                    count,
                    mine: group["viewerHasReacted"] == true,
                })
            })
            .collect(),
        // A maintainer can update the comments of others too.
        editable: subject["viewerCanUpdate"] == true && subject["viewerDidAuthor"] == true,
    }
}

fn gitlab_reactable(subject: &Value, viewer: &str) -> Reactable {
    let mut reactions: Vec<ReactionCount> = Vec::new();
    for award in list(&subject["awardEmoji"]) {
        let Some((content, ..)) = NAMES.iter().find(|row| award["name"] == row.4) else {
            continue;
        };
        let mine = !viewer.is_empty() && text(&award["user"]["username"]) == viewer;
        match reactions.iter_mut().find(|each| each.content == *content) {
            Some(held) => {
                held.count += 1;
                held.mine |= mine;
            }
            None => reactions.push(ReactionCount {
                content: *content,
                count: 1,
                mine,
            }),
        }
    }
    Reactable {
        id: text(&subject["id"]).to_owned(),
        reactions,
        editable: !viewer.is_empty() && text(&subject["author"]["username"]) == viewer,
    }
}

fn parse(host: PrHost, of: Subject, reply: &Value) -> Result<IssueReactions> {
    let data = &reply["data"];
    let github = host == PrHost::GitHub;
    let issue = &data[if github { "repository" } else { "project" }][of.field(host)];
    if text(&issue["id"]).is_empty() {
        return Err(Error::Parse("the host gave no reactions".to_owned()));
    }
    let viewer = text(&data["currentUser"]["username"]);
    let reactable = |subject: &Value| match github {
        true => github_reactable(subject),
        false => gitlab_reactable(subject, viewer),
    };
    let comments = if github { "comments" } else { "notes" };
    // Only a pull request has reviews and line comments.
    let threaded = list(&issue["reviewThreads"]).flat_map(|thread| list(&thread["comments"]));
    Ok(IssueReactions {
        issue: reactable(issue),
        comments: list(&issue[comments])
            .chain(list(&issue["reviews"]))
            .chain(threaded)
            .map(|comment| {
                let id = text(&comment["id"]);
                // GitLab's REST notes carry the number at the end of this id.
                let key = match github {
                    true => id,
                    false => id.rsplit('/').next().unwrap_or(id),
                };
                (key.to_owned(), reactable(comment))
            })
            .collect(),
    })
}

/// Reads with `read` until there is no next page, given each time where the last one ended.
fn paged(
    host: PrHost,
    of: Subject,
    mut read: impl FnMut(Option<&str>) -> Result<Value>,
) -> Result<IssueReactions> {
    let mut reply = read(None)?;
    let mut all = parse(host, of, &reply)?;
    for _ in 1..PAGES {
        let page = &reply["data"]["project"][of.field(host)]["notes"]["pageInfo"];
        let (true, Some(after)) = (page["hasNextPage"] == true, page["endCursor"].as_str()) else {
            break;
        };
        reply = read(Some(after))?;
        all.comments.extend(parse(host, of, &reply)?.comments);
    }
    Ok(all)
}

/// The reactions of issue `number` of `repo` and of its comments: the first 100 on GitHub,
/// those among the first 1,000 notes on GitLab.
pub fn issue_reactions(dir: &Path, repo: &RepoId, number: u64) -> Result<IssueReactions> {
    read(dir, repo, number, Subject::Issue)
}

/// The reactions of pull request `number` of `repo`, of its comments, reviews and line
/// comments, and which comments the reader may edit.
pub fn pr_reactions(dir: &Path, repo: &RepoId, number: u64) -> Result<IssueReactions> {
    read(dir, repo, number, Subject::PullRequest)
}

fn read(dir: &Path, repo: &RepoId, number: u64, of: Subject) -> Result<IssueReactions> {
    if let Some(forge) = crate::forge::forge(repo.host) {
        let dir = crate::git::absolute(dir)?;
        return forge.reactions(&dir, repo, number, of == Subject::PullRequest);
    }
    let dir = &absolute(dir)?;
    let hostname = ["api", "--hostname", &repo.domain, "graphql"];
    let (program, variables) = match repo.host {
        PrHost::GitHub => {
            let (owner, name) = repo.path.split_once('/').unwrap_or_default();
            let variables = vec![
                "-f".to_owned(),
                format!(
                    "query={}",
                    if of == Subject::Issue {
                        GITHUB_READ
                    } else {
                        GITHUB_PR_READ
                    }
                ),
                "-f".to_owned(),
                format!("owner={owner}"),
                "-f".to_owned(),
                format!("name={name}"),
                "-F".to_owned(),
                format!("number={number}"),
            ];
            ("gh", variables)
        }
        PrHost::GitLab => {
            let variables = vec![
                "-f".to_owned(),
                format!(
                    "query={}",
                    if of == Subject::Issue {
                        GITLAB_READ
                    } else {
                        GITLAB_PR_READ
                    }
                ),
                "-f".to_owned(),
                format!("fullPath={}", repo.path),
                "-f".to_owned(),
                format!("iid={number}"),
            ];
            ("glab", variables)
        }
        _ => return Ok(IssueReactions::default()),
    };
    let args: Vec<&str> = hostname
        .into_iter()
        .chain(variables.iter().map(String::as_str))
        .collect();
    paged(repo.host, of, |after| {
        let after = after.map(|after| format!("after={after}"));
        let mut args = args.clone();
        if let Some(after) = &after {
            args.extend(["-f", after]);
        }
        parse_json(&read_cli(dir, program, &args, number)?)
    })
}

/// The call that adds or removes the reader's reaction on the issue or comment `id` names.
pub(crate) fn reaction_call(
    repo: &RepoId,
    id: &str,
    content: Reaction,
    on: bool,
) -> Result<CliCall> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-=:/".contains(c))
    {
        return Err(Error::InvalidInput(
            "unsupported reaction subject".to_owned(),
        ));
    }
    let (program, query, name) = match repo.host {
        PrHost::GitHub => {
            let kind = if on { "addReaction" } else { "removeReaction" };
            let query = format!(
                "mutation($id: ID!, $content: ReactionContent!) {{ {kind}(input: {{subjectId: $id, content: $content}}) {{ reaction {{ content }} }} }}"
            );
            ("gh", query, format!("content={}", content.github()))
        }
        PrHost::GitLab => {
            let kind = if on {
                "awardEmojiAdd"
            } else {
                "awardEmojiRemove"
            };
            let query = format!(
                "mutation($id: AwardableID!, $name: String!) {{ {kind}(input: {{awardableId: $id, name: $name}}) {{ errors }} }}"
            );
            ("glab", query, format!("name={}", content.gitlab()))
        }
        _ => return Err(Error::InvalidInput("this host has no reactions".to_owned())),
    };
    let mut call = CliCall::new(
        program,
        &[
            "api",
            "--hostname",
            &repo.domain,
            "graphql",
            "-f",
            &format!("query={query}"),
            "-f",
            &format!("id={id}"),
            "-f",
            &name,
        ],
    );
    call.of = Some(repo.clone());
    Ok(call)
}

/// Why the host did not take a reaction, when it says so with a 200, as GitLab does.
pub(crate) fn refusal(reply: &str) -> Option<String> {
    let reply = parse_json(reply).ok()?;
    reply["data"]
        .as_object()
        .and_then(|data| data.values().find_map(|v| v["errors"][0].as_str()))
        .or_else(|| reply["errors"][0]["message"].as_str())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reactions_of_both_hosts_read_by_comment_id() {
        let group = |content: &str, total: u64, mine: bool| json!({"content": content, "viewerHasReacted": mine, "reactors": {"totalCount": total}});
        let github = json!({"data": {"repository": {"issue": {
            "id": "I_1",
            "reactionGroups": [group("HEART", 2, true), group("EYES", 0, false)],
            "comments": {"nodes": [{"id": "IC_2", "reactionGroups": [group("ROCKET", 1, false)]}]}
        }}}});
        let read = parse(PrHost::GitHub, Subject::Issue, &github).unwrap();
        let heart = ReactionCount {
            content: Reaction::Heart,
            count: 2,
            mine: true,
        };
        assert_eq!(read.issue.reactions, [heart]);
        assert_eq!(read.comments["IC_2"].reactions[0].content, Reaction::Rocket);

        let award = |name: &str, user: &str| json!({"name": name, "user": {"username": user}});
        let gitlab = json!({"data": {"currentUser": {"username": "me"}, "project": {"issue": {
            "id": "gid://gitlab/Issue/1",
            "awardEmoji": {"nodes": [award("tada", "me"), award("tada", "you"), award("moon", "me")]},
            "notes": {"nodes": [{"id": "gid://gitlab/Note/77", "awardEmoji": {"nodes": []}}]}
        }}}});
        let read = parse(PrHost::GitLab, Subject::Issue, &gitlab).unwrap();
        assert_eq!(read.issue.reactions.len(), 1);
        assert!(read.issue.reactions[0].mine && read.issue.reactions[0].count == 2);
        assert_eq!(read.comments["77"].id, "gid://gitlab/Note/77");
        assert!(parse(PrHost::GitHub, Subject::Issue, &json!({})).is_err());
        for content in Reaction::ALL {
            assert_eq!(content.row().0, content);
        }
    }

    #[test]
    fn a_pull_request_has_its_reviews_and_line_comments_and_what_may_be_edited() {
        let github = json!({"data": {"repository": {"pullRequest": {
            "id": "PR_1",
            "comments": {"nodes": [
                {"id": "IC_1", "viewerCanUpdate": true, "viewerDidAuthor": true},
                {"id": "IC_9", "viewerCanUpdate": true, "viewerDidAuthor": false}]},
            "reviews": {"nodes": [{"id": "PRR_2"}]},
            "reviewThreads": {"nodes": [{"comments": {"nodes": [
                {"id": "PRRC_3", "viewerCanUpdate": false}]}}]}
        }}}});
        let read = parse(PrHost::GitHub, Subject::PullRequest, &github).unwrap();
        assert_eq!(read.issue.id, "PR_1");
        let editable: Vec<_> = read
            .comments
            .iter()
            .map(|(id, c)| (id.as_str(), c.editable))
            .collect();
        assert_eq!(
            editable,
            [
                ("IC_1", true),
                ("IC_9", false),
                ("PRRC_3", false),
                ("PRR_2", false)
            ]
        );

        let note = |id: u64, author: &str| json!({"id": format!("gid://gitlab/Note/{id}"), "author": {"username": author}});
        let gitlab = json!({"data": {"currentUser": {"username": "me"}, "project": {"mergeRequest": {
            "id": "gid://gitlab/MergeRequest/1",
            "notes": {"nodes": [note(1, "me"), note(2, "you")]}
        }}}});
        let read = parse(PrHost::GitLab, Subject::PullRequest, &gitlab).unwrap();
        assert!(read.comments["1"].editable && !read.comments["2"].editable);
    }

    #[test]
    fn gitlab_notes_past_the_first_page_have_reactions_too() {
        let page = |note: u64, next: Option<&str>| {
            json!({"data": {"project": {"issue": {"id": "gid://gitlab/Issue/1",
                "notes": {"pageInfo": {"hasNextPage": next.is_some(), "endCursor": next},
                          "nodes": [{"id": format!("gid://gitlab/Note/{note}")}]}}}}})
        };
        let mut asked = Vec::new();
        let read = paged(PrHost::GitLab, Subject::Issue, |after| {
            asked.push(after.map(str::to_owned));
            Ok(match after {
                None => page(1, Some("c1")),
                _ => page(2, None),
            })
        })
        .unwrap();
        assert_eq!(asked, [None, Some("c1".to_owned())]);
        assert_eq!(read.comments.keys().collect::<Vec<_>>(), ["1", "2"]);
    }

    #[test]
    fn a_reaction_goes_as_its_hosts_name() {
        let repo = crate::items::repo_of_remote("git@gitlab.com:g/p.git").unwrap();
        let call = reaction_call(&repo, "gid://gitlab/Note/7", Reaction::Hooray, false).unwrap();
        let (line, _) = call.parts();
        assert!(
            line.contains("awardEmojiRemove") && line.ends_with("-f name=tada"),
            "{line}"
        );
        assert!(reaction_call(&repo, "a b", Reaction::Eyes, true).is_err());
    }
}
