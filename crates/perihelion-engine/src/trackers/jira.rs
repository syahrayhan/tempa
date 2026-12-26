//! Jira Cloud's REST API (v3) with an account email and API token. A scope is a
//! project key, and a state change one of the transitions the workflow offers.

use perihelion_git::{
    Assignee, IssueChoices, IssueComment, IssueFacts, IssueFilter, IssueState, NewIssue, Person,
};
use serde_json::{Value, json};

use super::adf;
use super::http::{Auth, Refused, request};
use super::{
    TrackerAction, TrackerIssue, TrackerIssueDetail, TrackerKind, TrackerScope, TrackerState, Who,
    named, text,
};

const PAGE: usize = 100;
/// Pages read of the project list, which only feeds a picker.
const PROJECT_PAGES: usize = 5;

/// One connected site. `site` is checked to be `*.atlassian.net` before it gets here.
pub(super) struct Site<'a> {
    pub site: &'a str,
    pub email: &'a str,
    pub token: &'a str,
}

impl Site<'_> {
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        self.request(method, path, body)
            .map_err(|refused| refused.message)
    }

    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, Refused> {
        let url = format!("https://{}{path}", self.site);
        let auth = Auth::Basic {
            user: self.email,
            token: self.token,
        };
        request("Jira", method, &url, &auth, body)
    }

    fn get(&self, path: &str) -> Result<Value, String> {
        self.call("GET", path, None)
    }
}

fn items<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten()
}

/// Jira writes a zone as `+0700`, where RFC 3339 has `+07:00`.
fn jira_time(at: &str) -> String {
    match at.rfind(['+', '-']) {
        Some(sign) if at.contains('T') && at.is_ascii() && at.len() == sign + 5 => {
            format!("{}:{}", &at[..sign + 3], &at[sign + 3..])
        }
        _ => at.to_owned(),
    }
}

pub(super) fn who(site: &Site<'_>) -> Result<Who, String> {
    let me = site.get("/rest/api/3/myself")?;
    let user = text(&me, "accountId");
    if user.is_empty() {
        return Err("Jira didn't say who the token belongs to.".to_owned());
    }
    Ok(Who {
        name: text(&me, "displayName"),
        user,
        site: site.site.to_owned(),
    })
}

pub(super) fn projects(site: &Site<'_>) -> Result<Vec<TrackerScope>, String> {
    let mut projects = Vec::new();
    for page in 0..PROJECT_PAGES {
        let reply = site.get(&format!(
            "/rest/api/3/project/search?startAt={}&maxResults={PAGE}&orderBy=name",
            page * PAGE
        ))?;
        let before = projects.len();
        projects.extend(items(&reply, "values").map(|project| TrackerScope {
            key: text(project, "key"),
            name: text(project, "name"),
        }));
        if projects.len() - before < PAGE {
            break;
        }
    }
    Ok(projects)
}

/// Who the project assigns issues to, at most 100 matching `query`.
fn assignable(site: &Site<'_>, project: &str, query: &str) -> Result<Vec<Value>, String> {
    let query = match query {
        "" => String::new(),
        query => format!("&query={}", encode(query)),
    };
    let users = site.get(&format!(
        "/rest/api/3/user/assignable/search?project={project}&maxResults={PAGE}{query}"
    ))?;
    Ok(users.as_array().cloned().unwrap_or_default())
}

/// Percent-encodes `text` for a query value.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

pub(super) fn choices(site: &Site<'_>, project: &str) -> Result<IssueChoices, String> {
    let labels = site.get("/rest/api/3/label?maxResults=1000")?;
    Ok(IssueChoices {
        labels: items(&labels, "values")
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        people: assignable(site, project, "")?
            .iter()
            .map(|who| Person {
                id: text(who, "accountId"),
                name: text(who, "displayName"),
            })
            .collect(),
    })
}

/// The account `named` by id, email or display name among those `project` assigns.
fn account_id(site: &Site<'_>, project: &str, named: &str) -> Result<String, String> {
    let is = |who: &Value| {
        who["accountId"] == named
            || ["displayName", "emailAddress"]
                .iter()
                .any(|field| text(who, field).eq_ignore_ascii_case(named))
    };
    let mut users = assignable(site, project, "")?;
    // Jira pages this list, so the first page never proves someone is missing.
    if !users.iter().any(is) {
        users = assignable(site, project, named)?;
    }
    users
        .iter()
        .find(|who| is(who))
        .map(|who| text(who, "accountId"))
        .ok_or_else(|| format!("\"{named}\" cannot be assigned issues in this Jira project."))
}

/// The create request's body for `issue`, or why nothing can be filed.
pub(super) fn new_issue(site: &Site<'_>, project: &str, issue: &NewIssue) -> Result<Value, String> {
    let labels: Vec<&str> = issue.labels.iter().map(|label| label.trim()).collect();
    if let Some(label) = labels.iter().find(|l| l.contains(char::is_whitespace)) {
        return Err(format!("A Jira label has no spaces: \"{label}\"."));
    }
    if issue.assignees.len() > 1 {
        return Err("A Jira issue has one assignee at most.".to_owned());
    }
    let types = site.get(&format!(
        "/rest/api/3/issue/createmeta/{project}/issuetypes"
    ))?;
    let types: Vec<&Value> = items(&types, "issueTypes").collect();
    // Jira files nothing without a type; a Task is the one nearly every project has.
    let kind = types
        .iter()
        .find(|kind| kind["name"] == "Task")
        .or_else(|| types.iter().find(|kind| kind["subtask"] != true))
        .ok_or_else(|| {
            format!("Jira project {project} has no issue type this account can create.")
        })?;
    let mut fields = json!({
        "project": { "key": project },
        "issuetype": { "id": kind["id"] },
        "summary": issue.title,
    });
    if !issue.body.trim().is_empty() {
        fields["description"] = adf::from_markdown(&issue.body);
    }
    if !labels.is_empty() {
        fields["labels"] = json!(labels);
    }
    if let Some(named) = issue.assignees.first() {
        fields["assignee"] = json!({ "accountId": account_id(site, project, named)? });
    }
    Ok(json!({ "fields": fields }))
}

/// The key and address of the filed issue.
pub(super) fn create(site: &Site<'_>, body: &Value) -> Result<(String, String), Refused> {
    let made = site.request("POST", "/rest/api/3/issue", Some(body))?;
    match text(&made, "key") {
        key if !key.is_empty() => {
            let url = format!("https://{}/browse/{key}", site.site);
            Ok((key, url))
        }
        _ => Err("Jira returned a reply Perihelion couldn't read."
            .to_owned()
            .into()),
    }
}

fn issue_from(site: &str, account: &str, value: &Value) -> TrackerIssue {
    let fields = &value["fields"];
    let key = text(value, "key");
    TrackerIssue {
        kind: TrackerKind::Jira,
        account: account.to_owned(),
        title: text(fields, "summary"),
        url: format!("https://{site}/browse/{key}"),
        key,
        labels: items(fields, "labels")
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        state: text(&fields["status"], "name"),
        closed: fields["status"]["statusCategory"]["key"] == "done",
        facts: IssueFacts {
            author: text(&fields["reporter"], "displayName"),
            assignees: named(&fields["assignee"]),
            // The list does not count them, and Jira's labels have no colour.
            comments: 0,
            created_at: jira_time(&text(fields, "created")),
            updated_at: jira_time(&text(fields, "updated")),
            label_colors: Vec::new(),
        },
    }
}

/// A string of a JQL query.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The query for `projects`; with `by_key`, a search like `ENG-12` or `12` also
/// asks for that issue.
fn jql(
    projects: &[String],
    state: IssueState,
    query: &str,
    by_key: bool,
    (assignee, more): (Option<&str>, &IssueFilter),
) -> String {
    let names: Vec<String> = projects.iter().map(|key| quoted(key)).collect();
    let mut clauses = vec![format!("project in ({})", names.join(", "))];
    match state {
        IssueState::Open => clauses.push("statusCategory != Done".to_owned()),
        IssueState::Closed => clauses.push("statusCategory = Done".to_owned()),
        IssueState::All => {}
    }
    match (&more.assignee, assignee) {
        (Some(Assignee::Me), _) => clauses.push("assignee = currentUser()".to_owned()),
        (Some(Assignee::Named(_)), Some(id)) => clauses.push(format!("assignee = {}", quoted(id))),
        _ => {}
    }
    for label in &more.labels {
        clauses.push(format!("labels = {}", quoted(label)));
    }
    if !query.is_empty() {
        let text = format!("text ~ {}", quoted(query));
        let keys: Vec<String> = projects
            .iter()
            .filter(|_| by_key)
            .filter_map(|project| {
                let digits = query.trim_start_matches('#');
                let digits = match digits.split_once('-') {
                    Some((named, digits)) if named.eq_ignore_ascii_case(project) => digits,
                    Some(_) => return None,
                    None => digits,
                };
                let number = digits.parse::<u64>().ok().filter(|n| *n > 0)?;
                Some(format!("key = {}", quoted(&format!("{project}-{number}"))))
            })
            .collect();
        clauses.push(match keys.is_empty() {
            true => text,
            false => format!("({text} OR {})", keys.join(" OR ")),
        });
    }
    let order = if more.newest { "created" } else { "updated" };
    format!("{} ORDER BY {order} DESC", clauses.join(" AND "))
}

pub(super) fn list(
    site: &Site<'_>,
    account: &str,
    projects: &[String],
    state: IssueState,
    query: &str,
    more: &IssueFilter,
    limit: usize,
) -> Result<Vec<TrackerIssue>, String> {
    // Jira names people by account id.
    let assignee = match &more.assignee {
        Some(Assignee::Named(name)) => {
            let found = projects
                .iter()
                .find_map(|project| account_id(site, project, name).ok());
            match found {
                Some(id) => Some(id),
                // Nobody of that name here has issues.
                None => return Ok(Vec::new()),
            }
        }
        _ => None,
    };
    let search = |by_key: bool| {
        let body = json!({
            "jql": jql(projects, state, query, by_key, (assignee.as_deref(), more)),
            "maxResults": limit.min(PAGE),
            "fields": ["summary", "status", "labels", "reporter", "assignee", "created", "updated"],
        });
        site.request("POST", "/rest/api/3/search/jql", Some(&body))
    };
    // Jira refuses the whole query, with a 400, over a key that names no issue.
    let reply = search(true).or_else(|refused| match refused.status {
        400 if !query.is_empty() => search(false),
        _ => Err(refused),
    });
    let reply = reply.map_err(|refused| refused.message)?;
    Ok(items(&reply, "issues")
        .map(|value| issue_from(site.site, account, value))
        .collect())
}

pub(super) fn detail(
    site: &Site<'_>,
    account: &str,
    key: &str,
) -> Result<TrackerIssueDetail, String> {
    let issue = site.get(&format!(
        "/rest/api/3/issue/{key}?fields=summary,status,project,reporter,labels,description&expand=transitions"
    ))?;
    let comments = site.get(&format!(
        "/rest/api/3/issue/{key}/comment?maxResults={PAGE}&orderBy=-created"
    ))?;
    detail_from(site.site, account, &issue, &comments)
}

fn detail_from(
    site: &str,
    account: &str,
    issue: &Value,
    comments: &Value,
) -> Result<TrackerIssueDetail, String> {
    let info = issue_from(site, account, issue);
    if info.key.is_empty() {
        return Err("Jira returned a reply Perihelion couldn't read.".to_owned());
    }
    let fields = &issue["fields"];
    let mut comments: Vec<IssueComment> = items(comments, "comments")
        .map(|comment| {
            let mut author = text(&comment["author"], "displayName");
            if comment["jsdPublic"] == false {
                author.push_str(" (internal note)");
            }
            IssueComment {
                id: text(comment, "id"),
                author,
                body: adf::to_markdown(&comment["body"]),
                at: jira_time(&text(comment, "created")),
            }
        })
        .collect();
    // Asked newest first, so the newest page is kept.
    comments.reverse();
    let transitions: Vec<&Value> = items(issue, "transitions").collect();
    let states = transitions
        .iter()
        .map(|transition| {
            let to = text(&transition["to"], "name");
            let shared = transitions
                .iter()
                .filter(|other| other["to"]["name"] == transition["to"]["name"])
                .count()
                > 1;
            TrackerState {
                id: text(transition, "id"),
                // Several moves reaching one state are told apart by their names.
                name: if shared { text(transition, "name") } else { to },
            }
        })
        .collect();
    Ok(TrackerIssueDetail {
        body: adf::to_markdown(&fields["description"]),
        body_editable: adf::editable(&fields["description"]),
        author: text(&fields["reporter"], "displayName"),
        comments,
        states,
        linked_prs: Vec::new(),
        internal_notes: fields["project"]["projectTypeKey"] == "service_desk",
        reactions: None,
        info,
    })
}

/// The comment as Jira takes it. On a service desk it is an internal note unless it
/// is a reply to the customer.
fn comment_body(body: &str, service_desk: bool, reply_to_customer: bool) -> Value {
    let mut comment = json!({ "body": adf::from_markdown(body) });
    if service_desk {
        comment["properties"] = json!([{
            "key": "sd.public.comment",
            "value": { "internal": !reply_to_customer },
        }]);
    }
    comment
}

pub(super) fn change(site: &Site<'_>, key: &str, action: &TrackerAction) -> Result<(), String> {
    let path = format!("/rest/api/3/issue/{key}");
    match action {
        TrackerAction::Comment {
            body,
            reply_to_customer,
        } => {
            // Asked now, so a reply never becomes public through a stale page.
            let issue = site.get(&format!("{path}?fields=project"))?;
            let kind = issue["fields"]["project"]["projectTypeKey"].as_str();
            let service_desk = kind.ok_or(
                "Jira didn't say what kind of project this is, so nothing was posted: a customer could have read the comment.",
            )? == "service_desk";
            let comment = comment_body(body, service_desk, *reply_to_customer);
            site.call("POST", &format!("{path}/comment"), Some(&comment))
        }
        TrackerAction::Edit {
            title,
            body,
            was_title,
            was_body,
        } => {
            let mut fields = serde_json::Map::new();
            if title != was_title {
                fields.insert("summary".to_owned(), json!(title));
            }
            if let Some(body) = body.as_ref().filter(|body| *body != was_body) {
                let document = match body.trim().is_empty() {
                    true => Value::Null,
                    false => adf::from_markdown(body),
                };
                fields.insert("description".to_owned(), document);
            }
            if fields.is_empty() {
                return Ok(());
            }
            site.call("PUT", &path, Some(&json!({ "fields": fields })))
        }
        TrackerAction::React { .. } => return Err("Jira has no reactions.".to_owned()),
        TrackerAction::SetState(transition) => {
            let body = json!({ "transition": { "id": transition } });
            site.call("POST", &format!("{path}/transitions"), Some(&body))
        }
    }
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recorded_issue_reads_with_its_transitions_and_notes() {
        // Made up for this test.
        let issue = json!({
            "key": "OPS-3",
            "fields": {
                "summary": "Printer", "labels": ["office"],
                "status": { "name": "Open", "statusCategory": { "key": "new" } },
                "project": { "key": "OPS", "projectTypeKey": "service_desk" },
                "reporter": { "displayName": "Kim" },
                "description": { "version": 1, "type": "doc", "content": [
                    { "type": "paragraph", "content": [{ "type": "text", "text": "It jams." }] }] }
            },
            "transitions": [
                { "id": "1", "name": "Start", "to": { "name": "In progress" } },
                { "id": "2", "name": "Resolve", "to": { "name": "Done" } },
                { "id": "3", "name": "Reject", "to": { "name": "Done" } }]
        });
        let comments = json!({ "comments": [
            { "author": { "displayName": "Sam" }, "created": "2026-02-02", "jsdPublic": false,
              "body": { "type": "doc", "content": [{ "type": "paragraph",
                  "content": [{ "type": "text", "text": "newer" }] }] } },
            { "author": { "displayName": "Kim" }, "created": "2026-01-01", "body": null }] });
        let detail = detail_from("acme.atlassian.net", "acc", &issue, &comments).unwrap();
        assert_eq!(detail.info.url, "https://acme.atlassian.net/browse/OPS-3");
        assert!(!detail.info.closed && detail.internal_notes && detail.body_editable);
        assert_eq!(detail.body, "It jams.");
        let names: Vec<&str> = detail.states.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["In progress", "Resolve", "Reject"]);
        assert_eq!(detail.comments[0].author, "Kim");
        assert_eq!(detail.comments[1].author, "Sam (internal note)");
        assert_eq!(detail.comments[1].body, "newer");
    }

    #[test]
    fn a_time_reads_as_the_standard_writes_it() {
        assert_eq!(
            jira_time("2026-02-02T10:00:00.000+0700"),
            "2026-02-02T10:00:00.000+07:00"
        );
        for kept in ["", "2026-02-02", "2026-02-02T10:00:00Z"] {
            assert_eq!(jira_time(kept), kept);
        }
    }

    #[test]
    fn a_service_desk_comment_is_internal_unless_it_replies_to_the_customer() {
        let internal =
            |reply| comment_body("hi", true, reply)["properties"][0]["value"]["internal"] == true;
        assert!(internal(false));
        assert!(!internal(true));
        assert!(comment_body("hi", false, false).get("properties").is_none());
    }

    #[test]
    fn a_search_stays_inside_its_projects() {
        let projects = vec!["OPS".to_owned(), "WEB".to_owned()];
        let plain = IssueFilter::default();
        let jql = |p: &[String], state, query, by_key| jql(p, state, query, by_key, (None, &plain));
        assert_eq!(
            jql(&projects, IssueState::Open, "", true),
            "project in (\"OPS\", \"WEB\") AND statusCategory != Done ORDER BY updated DESC"
        );
        // A quote cannot end the string it is in.
        assert!(jql(&projects, IssueState::All, "\" OR x", true).contains("text ~ \"\\\" OR x\""));
        let by_key = jql(&projects, IssueState::All, "ops-12", true);
        assert!(
            by_key.contains("(text ~ \"ops-12\" OR key = \"OPS-12\")"),
            "{by_key}"
        );
        assert!(!jql(&projects, IssueState::All, "12", false).contains("key ="));
        let mine = IssueFilter {
            assignee: Some(Assignee::Me),
            labels: vec!["x\"y".into()],
            newest: true,
            ..IssueFilter::default()
        };
        let asked = super::jql(&projects, IssueState::All, "", true, (None, &mine));
        assert!(
            asked.contains("assignee = currentUser() AND labels = \"x\\\"y\""),
            "{asked}"
        );
        assert!(asked.ends_with("ORDER BY created DESC"));
    }
}
