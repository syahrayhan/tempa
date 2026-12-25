//! Linear's GraphQL API with a personal API key. A scope is a team key (`ENG`), an
//! issue key its identifier (`ENG-123`), and a state one of the team's workflow states.

use perihelion_git::{IssueComment, IssueState, ItemRef};
use serde_json::{Value, json};

use super::http::{Auth, send};
use super::{
    TrackerAction, TrackerIssue, TrackerIssueDetail, TrackerKind, TrackerScope, TrackerState, Who,
    text,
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
const ISSUE: &str = "identifier title url state { name type } labels { nodes { name } }";

fn call(key: &str, query: &str, variables: Value) -> Result<Value, String> {
    let body = json!({ "query": query, "variables": variables });
    let mut reply = send("Linear", "POST", ENDPOINT, &Auth::Key(key), Some(&body))?;
    match reply["data"].take() {
        Value::Null => Err("Linear returned a reply Perihelion couldn't read.".to_owned()),
        data => Ok(data),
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
    }
}

fn filter(teams: &[String], state: IssueState, query: &str) -> Value {
    let mut filter = json!({ "team": { "key": { "in": teams } } });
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
    limit: usize,
) -> Result<Vec<TrackerIssue>, String> {
    let data = call(
        key,
        &format!(
            "query($first: Int!, $filter: IssueFilter!) {{ \
             issues(first: $first, filter: $filter, orderBy: updatedAt) {{ nodes {{ {ISSUE} }} }} }}"
        ),
        json!({ "first": limit.min(100), "filter": filter(teams, state, query) }),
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
             comments(first: 100) {{ nodes {{ body createdAt user {{ displayName }} botActor {{ name }} }} }} \
             attachments(first: 50) {{ nodes {{ url title }} }} }} }}"
        ),
        json!({ "id": issue }),
    )?;
    detail_from(account, &data["issue"])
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
        let open = filter(&["ENG".into()], IssueState::Open, "ENG-12");
        assert_eq!(open["team"]["key"]["in"], json!(["ENG"]));
        assert_eq!(open["state"]["type"]["nin"], json!(CLOSED));
        assert_eq!(open["or"][2]["number"]["eq"], 12);
        let all = filter(&["ENG".into()], IssueState::All, "");
        assert!(all.get("state").is_none() && all.get("or").is_none());
    }
}
