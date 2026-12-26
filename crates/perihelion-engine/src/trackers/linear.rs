//! Linear's GraphQL API with a personal API key. A scope is a team key (`ENG`), an
//! issue key its identifier (`ENG-123`), and a state one of the team's workflow states.

use perihelion_git::{
    Assignee, IssueChoices, IssueComment, IssueFacts, IssueFilter, IssueReactions, IssueState,
    ItemRef, NewIssue, Person, Reactable, Reaction, ReactionCount,
};
use serde_json::{Value, json};

use super::http::{Auth, Refused, request, send};
use super::{
    TrackerAction, TrackerIssue, TrackerIssueDetail, TrackerKind, TrackerScope, TrackerState, Who,
    named, text,
};

const ENDPOINT: &str = "https://api.linear.app/graphql";
const CLOSED: [&str; 3] = ["completed", "canceled", "duplicate"];
/// The order Linear lists a workflow in; within a type, its own position decides.
const STATE_ORDER: [&str; 7] = [
    "triage",
    "backlog",
    "unstarted",
    "started",
    "completed",
    "canceled",
    "duplicate",
];
/// Linear takes the emoji on a write and may answer with its short name.
const SHORT_NAMES: [&str; 8] = [
    "+1", "-1", "smile", "tada", "confused", "heart", "rocket", "eyes",
];
const REACTIONS: &str = "reactions { id emoji user { id } }";
const ISSUE: &str = "identifier title url createdAt updatedAt state { name type } \
     labels { nodes { name color } } creator { displayName } assignee { displayName }";

fn call(key: &str, query: &str, variables: Value) -> Result<Value, String> {
    let body = json!({ "query": query, "variables": variables });
    let mut reply = send("Linear", "POST", ENDPOINT, &Auth::Key(key), Some(&body))?;
    match reply["data"].take() {
        Value::Null => Err("Linear returned a reply Perihelion couldn't read.".to_owned()),
        data => Ok(data),
    }
}

/// A team's id with the labels (the workspace's too) and members it offers.
struct Team {
    id: String,
    labels: Vec<(String, String)>,
    members: Vec<Value>,
}

fn team(key: &str, team: &str) -> Result<Team, String> {
    let data = call(
        key,
        "query($key: String!) { teams(first: 1, filter: { key: { eq: $key } }) { nodes { id \
         labels(first: 250) { nodes { id name } } \
         members(first: 250) { nodes { id displayName email } } } } \
         issueLabels(first: 250, filter: { team: { null: true } }) { nodes { id name } } }",
        json!({ "key": team }),
    )?;
    let found = nodes(&data["teams"])
        .next()
        .ok_or_else(|| format!("No Linear team has the key {team}."))?;
    Ok(Team {
        id: text(found, "id"),
        labels: nodes(&found["labels"])
            .chain(nodes(&data["issueLabels"]))
            .map(|label| (text(label, "id"), text(label, "name")))
            .collect(),
        members: nodes(&found["members"]).cloned().collect(),
    })
}

pub(super) fn choices(key: &str, scope: &str) -> Result<IssueChoices, String> {
    let team = team(key, scope)?;
    Ok(IssueChoices {
        labels: team.labels.into_iter().map(|(_, name)| name).collect(),
        people: team
            .members
            .iter()
            .map(|who| Person {
                id: text(who, "id"),
                name: text(who, "displayName"),
            })
            .collect(),
    })
}

/// The mutation's variables for `issue` in the team `scope`, or why nothing can be filed.
pub(super) fn new_issue(key: &str, scope: &str, issue: &NewIssue) -> Result<Value, String> {
    variables(&team(key, scope)?, issue)
}

fn variables(team: &Team, issue: &NewIssue) -> Result<Value, String> {
    let labels = issue
        .labels
        .iter()
        .map(|name| {
            let name = name.trim();
            team.labels
                .iter()
                .find(|(_, each)| each.eq_ignore_ascii_case(name))
                .map(|(id, _)| id.clone())
                .ok_or_else(|| format!("Linear has no label named \"{name}\" for this team."))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut input = json!({ "teamId": team.id, "title": issue.title,
        "description": issue.body, "labelIds": labels });
    match issue.assignees.as_slice() {
        [] => {}
        [named] => {
            let member = team
                .members
                .iter()
                .find(|who| {
                    who["id"] == named.as_str()
                        || ["email", "displayName"]
                            .iter()
                            .any(|field| text(who, field).eq_ignore_ascii_case(named))
                })
                .ok_or_else(|| format!("\"{named}\" is not a member of this Linear team."))?;
            input["assigneeId"] = member["id"].clone();
        }
        _ => return Err("A Linear issue has one assignee at most.".to_owned()),
    }
    Ok(json!({ "input": input }))
}

/// The key and address of the filed issue.
pub(super) fn create(key: &str, variables: &Value) -> Result<(String, String), Refused> {
    let body = json!({
        "query": "mutation($input: IssueCreateInput!) { issueCreate(input: $input) { success issue { identifier url } } }",
        "variables": variables,
    });
    let reply = request("Linear", "POST", ENDPOINT, &Auth::Key(key), Some(&body))?;
    let made = &reply["data"]["issueCreate"];
    let issue = &made["issue"];
    match (made["success"] == true, text(issue, "identifier")) {
        (true, key) if !key.is_empty() => Ok((key, text(issue, "url"))),
        // A plain "no" files nothing; an answer without the issue says nothing either way.
        _ if made["success"] == false => Err(Refused {
            status: 200,
            message: "Linear did not file the issue.".to_owned(),
        }),
        _ => Err("Linear returned a reply Perihelion couldn't read."
            .to_owned()
            .into()),
    }
}

fn nodes(value: &Value) -> impl Iterator<Item = &Value> {
    value["nodes"].as_array().into_iter().flatten()
}

pub(super) fn who(key: &str) -> Result<Who, String> {
    let data = call(
        key,
        "query { viewer { id name displayName } organization { urlKey } }",
        json!({}),
    )?;
    let viewer = &data["viewer"];
    let name = match text(viewer, "displayName") {
        name if name.is_empty() => text(viewer, "name"),
        name => name,
    };
    let site = text(&data["organization"], "urlKey");
    let user = text(viewer, "id");
    if user.is_empty() || site.is_empty() {
        return Err("Linear didn't say who the key belongs to.".to_owned());
    }
    Ok(Who { name, user, site })
}

pub(super) fn teams(key: &str) -> Result<Vec<TrackerScope>, String> {
    let data = call(
        key,
        "query { teams(first: 250) { nodes { key name } } }",
        json!({}),
    )?;
    Ok(nodes(&data["teams"])
        .map(|team| TrackerScope {
            key: text(team, "key"),
            name: text(team, "name"),
        })
        .collect())
}

fn issue_from(account: &str, value: &Value) -> TrackerIssue {
    let state = &value["state"];
    TrackerIssue {
        kind: TrackerKind::Linear,
        account: account.to_owned(),
        key: text(value, "identifier"),
        title: text(value, "title"),
        url: text(value, "url"),
        labels: nodes(&value["labels"])
            .map(|label| text(label, "name"))
            .collect(),
        state: text(state, "name"),
        closed: CLOSED.contains(&state["type"].as_str().unwrap_or_default()),
        facts: IssueFacts {
            author: text(&value["creator"], "displayName"),
            assignees: named(&value["assignee"]),
            // The list does not count them.
            comments: 0,
            created_at: text(value, "createdAt"),
            updated_at: text(value, "updatedAt"),
            label_colors: nodes(&value["labels"])
                .map(|label| text(label, "color").trim_start_matches('#').to_owned())
                .collect(),
        },
    }
}

fn filter(teams: &[String], state: IssueState, query: &str, more: &IssueFilter) -> Value {
    let mut filter = json!({ "team": { "key": { "in": teams } } });
    match &more.assignee {
        Some(Assignee::Me) => filter["assignee"] = json!({ "isMe": { "eq": true } }),
        Some(Assignee::Named(name)) => {
            filter["assignee"] = json!({ "displayName": { "eqIgnoreCase": name } });
        }
        None => {}
    }
    if !more.labels.is_empty() {
        let all: Vec<Value> = more
            .labels
            .iter()
            .map(|name| json!({ "labels": { "some": { "name": { "eqIgnoreCase": name } } } }))
            .collect();
        filter["and"] = json!(all);
    }
    match state {
        IssueState::Open => filter["state"] = json!({ "type": { "nin": CLOSED } }),
        IssueState::Closed => filter["state"] = json!({ "type": { "in": CLOSED } }),
        IssueState::All => {}
    }
    if !query.is_empty() {
        let mut any = vec![
            json!({ "title": { "containsIgnoreCase": query } }),
            json!({ "description": { "containsIgnoreCase": query } }),
        ];
        // `ENG-12`, `#12` or `12` also asks for that one issue.
        let digits = query.rsplit(['-', '#']).next().unwrap_or_default();
        if let Ok(number) = digits.parse::<u32>() {
            any.push(json!({ "number": { "eq": number } }));
        }
        filter["or"] = json!(any);
    }
    filter
}

pub(super) fn list(
    key: &str,
    account: &str,
    teams: &[String],
    state: IssueState,
    query: &str,
    more: &IssueFilter,
    limit: usize,
) -> Result<Vec<TrackerIssue>, String> {
    let order = if more.newest {
        "createdAt"
    } else {
        "updatedAt"
    };
    let data = call(
        key,
        &format!(
            "query($first: Int!, $filter: IssueFilter!) {{ \
             issues(first: $first, filter: $filter, orderBy: {order}) {{ nodes {{ {ISSUE} }} }} }}"
        ),
        json!({ "first": limit.min(100), "filter": filter(teams, state, query, more) }),
    )?;
    Ok(nodes(&data["issues"])
        .map(|value| issue_from(account, value))
        .collect())
}

pub(super) fn detail(key: &str, account: &str, issue: &str) -> Result<TrackerIssueDetail, String> {
    let data = call(
        key,
        &format!(
            "query($id: String!) {{ issue(id: $id) {{ {ISSUE} description \
             creator {{ displayName }} botActor {{ name }} \
             team {{ states(first: 100) {{ nodes {{ id name type position }} }} }} \
             comments(first: 100) {{ nodes {{ id body createdAt user {{ displayName }} botActor {{ name }} {REACTIONS} }} }} \
             attachments(first: 50) {{ nodes {{ url title }} }} {REACTIONS} }} viewer {{ id }} }}"
        ),
        json!({ "id": issue }),
    )?;
    let mut detail = detail_from(account, &data["issue"])?;
    detail.reactions = Some(reactions_from(&data));
    Ok(detail)
}

fn content_of(emoji: &str) -> Option<Reaction> {
    Reaction::ALL
        .into_iter()
        .zip(SHORT_NAMES)
        .find(|(content, short)| emoji == *short || emoji == content.emoji())
        .map(|(content, _)| content)
}

fn counted(subject: &Value, viewer: &str) -> Reactable {
    let mut reactions: Vec<ReactionCount> = Vec::new();
    for each in subject["reactions"].as_array().into_iter().flatten() {
        let Some(content) = content_of(&text(each, "emoji")) else {
            continue;
        };
        let mine = !viewer.is_empty() && each["user"]["id"] == viewer;
        match reactions.iter_mut().find(|held| held.content == content) {
            Some(held) => {
                held.count += 1;
                held.mine |= mine;
            }
            None => reactions.push(ReactionCount {
                content,
                count: 1,
                mine,
            }),
        }
    }
    Reactable {
        id: text(subject, "id"),
        reactions,
        editable: false,
    }
}

fn reactions_from(data: &Value) -> IssueReactions {
    let viewer = text(&data["viewer"], "id");
    let issue = &data["issue"];
    IssueReactions {
        issue: counted(issue, &viewer),
        comments: nodes(&issue["comments"])
            .map(|comment| (text(comment, "id"), counted(comment, &viewer)))
            .collect(),
    }
}

/// Adds or removes the key owner's reaction. The comment is looked for on the issue, so
/// no other issue's is touched.
fn react(
    key: &str,
    issue: &str,
    comment: Option<&str>,
    content: Reaction,
    on: bool,
) -> Result<(), String> {
    let data = call(
        key,
        &format!(
            "query($id: String!) {{ issue(id: $id) {{ id {REACTIONS} \
             comments(first: 100) {{ nodes {{ id {REACTIONS} }} }} }} viewer {{ id }} }}"
        ),
        json!({ "id": issue }),
    )?;
    let (subject, field) = match comment {
        None => (&data["issue"], "issueId"),
        Some(wanted) => (
            nodes(&data["issue"]["comments"])
                .find(|each| each["id"] == wanted)
                .ok_or("That comment is not on this issue.")?,
            "commentId",
        ),
    };
    let viewer = &data["viewer"]["id"];
    let mine = subject["reactions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|each| {
            each["user"]["id"] == *viewer && content_of(&text(each, "emoji")) == Some(content)
        });
    match (on, mine) {
        (true, None) => {
            let mut input = json!({ "emoji": content.emoji() });
            input[field] = subject["id"].clone();
            let data = call(
                key,
                "mutation($input: ReactionCreateInput!) { reactionCreate(input: $input) { success } }",
                json!({ "input": input }),
            )?;
            applied(&data, "reactionCreate")
        }
        (false, Some(mine)) => {
            let data = call(
                key,
                "mutation($id: String!) { reactionDelete(id: $id) { success } }",
                json!({ "id": mine["id"] }),
            )?;
            applied(&data, "reactionDelete")
        }
        // Already as asked.
        _ => Ok(()),
    }
}

fn author(value: &Value, user: &str) -> String {
    match text(&value[user], "displayName") {
        name if name.is_empty() => text(&value["botActor"], "name"),
        name => name,
    }
}

fn detail_from(account: &str, value: &Value) -> Result<TrackerIssueDetail, String> {
    let info = issue_from(account, value);
    if info.key.is_empty() {
        return Err("Linear has no such issue.".to_owned());
    }
    let mut comments: Vec<IssueComment> = nodes(&value["comments"])
        .map(|comment| IssueComment {
            id: text(comment, "id"),
            author: author(comment, "user"),
            body: text(comment, "body"),
            at: text(comment, "createdAt"),
        })
        .collect();
    comments.sort_by(|a, b| a.at.cmp(&b.at));
    let mut states: Vec<&Value> = nodes(&value["team"]["states"]).collect();
    let rank = |state: &Value| {
        let kind = state["type"].as_str().unwrap_or_default();
        let at = STATE_ORDER.iter().position(|each| *each == kind);
        (
            at.unwrap_or(STATE_ORDER.len()),
            state["position"].as_f64().unwrap_or_default(),
        )
    };
    states.sort_by(|a, b| {
        let (a, b) = (rank(a), rank(b));
        a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
    });
    Ok(TrackerIssueDetail {
        body: text(value, "description"),
        body_editable: true,
        author: author(value, "creator"),
        comments,
        states: states
            .into_iter()
            .map(|state| TrackerState {
                id: text(state, "id"),
                name: text(state, "name"),
            })
            .collect(),
        linked_prs: nodes(&value["attachments"])
            .map(|link| (text(link, "title"), text(link, "url")))
            .filter(|(_, url)| ItemRef::parse(url).is_some_and(|item| !item.issue))
            .collect(),
        internal_notes: false,
        reactions: None,
        info,
    })
}

fn applied(data: &Value, mutation: &str) -> Result<(), String> {
    if data[mutation]["success"] == true {
        Ok(())
    } else {
        Err("Linear did not apply the change.".to_owned())
    }
}

pub(super) fn change(key: &str, issue: &str, action: &TrackerAction) -> Result<(), String> {
    let update = |input: Value| {
        let data = call(
            key,
            "mutation($id: String!, $input: IssueUpdateInput!) { issueUpdate(id: $id, input: $input) { success } }",
            json!({ "id": issue, "input": input }),
        )?;
        applied(&data, "issueUpdate")
    };
    match action {
        TrackerAction::Comment { body, .. } => {
            // A comment names the issue by its id, not by its identifier.
            let data = call(
                key,
                "query($id: String!) { issue(id: $id) { id } }",
                json!({ "id": issue }),
            )?;
            let id = text(&data["issue"], "id");
            let data = call(
                key,
                "mutation($input: CommentCreateInput!) { commentCreate(input: $input) { success } }",
                json!({ "input": { "issueId": id, "body": body } }),
            )?;
            applied(&data, "commentCreate")
        }
        TrackerAction::Edit {
            title,
            body,
            was_title,
            was_body,
        } => {
            let mut input = serde_json::Map::new();
            if title != was_title {
                input.insert("title".to_owned(), json!(title));
            }
            if let Some(body) = body.as_ref().filter(|body| *body != was_body) {
                input.insert("description".to_owned(), json!(body));
            }
            if input.is_empty() {
                return Ok(());
            }
            update(Value::Object(input))
        }
        TrackerAction::SetState(state) => update(json!({ "stateId": state })),
        TrackerAction::React {
            comment,
            content,
            on,
        } => react(key, issue, comment.as_deref(), *content, *on),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recorded_issue_reads_with_its_states_in_workflow_order() {
        // Made up for this test.
        let value = json!({
            "identifier": "ENG-7", "title": "Crash", "url": "https://linear.app/acme/issue/ENG-7/crash",
            "state": { "name": "Done", "type": "completed" },
            "labels": { "nodes": [{ "name": "bug" }] },
            "description": "Steps", "creator": null, "botActor": { "name": "Forms" },
            "team": { "states": { "nodes": [
                { "id": "d", "name": "Done", "type": "completed", "position": 1.0 },
                { "id": "b", "name": "Later", "type": "backlog", "position": 2.0 },
                { "id": "a", "name": "Soon", "type": "backlog", "position": 1.0 }] } },
            "comments": { "nodes": [
                { "body": "second", "createdAt": "2026-02-02T00:00:00Z", "user": { "displayName": "kim" } },
                { "body": "first", "createdAt": "2026-01-01T00:00:00Z", "user": null, "botActor": { "name": "Sync" } }] },
            "attachments": { "nodes": [
                { "title": "Fix it", "url": "https://github.com/o/r/pull/3" },
                { "title": "A thread", "url": "https://example.com/t" }] }
        });
        let detail = detail_from("acc", &value).unwrap();
        assert!(detail.info.closed);
        assert_eq!(detail.info.labels, ["bug"]);
        assert_eq!(detail.author, "Forms");
        let order: Vec<&str> = detail.states.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(order, ["Soon", "Later", "Done"]);
        assert_eq!(detail.comments[0].author, "Sync");
        assert_eq!(detail.comments[1].body, "second");
        assert_eq!(detail.linked_prs.len(), 1);
        assert!(detail_from("acc", &Value::Null).is_err());
    }

    #[test]
    fn the_filter_names_the_teams_the_state_and_the_search() {
        let plain = IssueFilter::default();
        let open = filter(&["ENG".into()], IssueState::Open, "ENG-12", &plain);
        assert_eq!(open["team"]["key"]["in"], json!(["ENG"]));
        assert_eq!(open["state"]["type"]["nin"], json!(CLOSED));
        assert_eq!(open["or"][2]["number"]["eq"], 12);
        let all = filter(&["ENG".into()], IssueState::All, "", &plain);
        assert!(all.get("state").is_none() && all.get("or").is_none());
        let mine = IssueFilter {
            assignee: Some(Assignee::Me),
            labels: vec!["bug".into()],
            newest: false,
            ..IssueFilter::default()
        };
        let mine = filter(&["ENG".into()], IssueState::Open, "", &mine);
        assert_eq!(mine["assignee"]["isMe"]["eq"], true);
        assert_eq!(
            mine["and"][0]["labels"]["some"]["name"]["eqIgnoreCase"],
            "bug"
        );
    }
}
