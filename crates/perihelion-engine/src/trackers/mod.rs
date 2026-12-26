//! Linear and Jira Cloud: the connected accounts, which teams or projects each Perihelion
//! project reads, and their issues. A key is kept in the secret store only; the
//! database holds who it belongs to. Every call here may block on the network, so
//! call it off the UI thread.

mod adf;
mod create;
pub(crate) mod http;
mod jira;
mod linear;
#[cfg(test)]
pub(crate) mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use perihelion_core::{ProjectId, Thread, ThreadId};
use perihelion_git::{
    IssueChoices, IssueComment, IssueFacts, IssueFilter, IssueReactions, IssueState, NewIssue,
    Reaction,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use create::CreatedIssue;

use crate::ci_fix::work_prompt;
use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::linked::LinkedItem;
use crate::secrets::{EnvVar, VarKind};

const STATE_KEY: &str = "issue_trackers";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackerKind {
    Linear,
    Jira,
}

impl TrackerKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Linear => "Linear",
            Self::Jira => "Jira",
        }
    }

    /// What one of its scopes is called.
    pub fn scope_noun(self) -> &'static str {
        match self {
            Self::Linear => "team",
            Self::Jira => "project",
        }
    }
}

/// One connected account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerAccount {
    pub id: String,
    pub kind: TrackerKind,
    /// The name the tracker gave for the key's owner.
    pub name: String,
    /// The tracker's id of that person.
    user: String,
    /// Linear's workspace key, or the Jira host.
    pub site: String,
    /// The Jira account's email; empty for Linear.
    pub email: String,
    /// The key, as a sensitive row: its value is in the secret store.
    secret: Vec<EnvVar>,
}

/// What the user typed to connect. Never `Debug`: `token` is the key.
#[derive(Clone, Default)]
pub struct TrackerCredential {
    pub token: String,
    /// Jira only.
    pub site: String,
    /// Jira only.
    pub email: String,
    /// Set it to give up while the key is checked: nothing is saved then.
    pub cancelled: Arc<AtomicBool>,
}

/// A Linear team or Jira project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackerScope {
    pub key: String,
    pub name: String,
}

/// What a project reads: scopes of one account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerBinding {
    pub account: String,
    pub scopes: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    accounts: Vec<TrackerAccount>,
    bindings: BTreeMap<String, TrackerBinding>,
}

/// Who a key belongs to.
struct Who {
    name: String,
    user: String,
    site: String,
}

/// An issue of a tracker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackerIssue {
    pub kind: TrackerKind,
    /// The account it is read with.
    pub account: String,
    /// Such as `ENG-123`.
    pub key: String,
    pub title: String,
    pub url: String,
    pub labels: Vec<String>,
    /// The state's name, such as `In progress`.
    pub state: String,
    pub closed: bool,
    pub facts: IssueFacts,
}

/// Where an issue can be moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackerState {
    pub id: String,
    pub name: String,
}

/// One issue with its conversation. Everything in it was written by other people.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackerIssueDetail {
    pub info: TrackerIssue,
    /// Markdown.
    pub body: String,
    /// False when saving the Markdown would drop part of what Jira holds.
    pub body_editable: bool,
    pub author: String,
    /// Oldest first, at most 100.
    pub comments: Vec<IssueComment>,
    pub states: Vec<TrackerState>,
    /// Title and address of each linked pull request (Linear).
    pub linked_prs: Vec<(String, String)>,
    /// A Jira service desk issue: a comment is internal unless it replies to the customer.
    pub internal_notes: bool,
    /// `None` on Jira, which has none.
    pub reactions: Option<IssueReactions>,
}

/// A change to a tracker issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrackerAction {
    Comment {
        body: String,
        reply_to_customer: bool,
    },
    /// `None` leaves the description as it is. `was_title` and `was_body` are what the
    /// edit started from: it is refused when the tracker holds something else by now,
    /// and only what differs from them is sent.
    Edit {
        title: String,
        body: Option<String>,
        was_title: String,
        was_body: String,
    },
    /// The id of a [`TrackerState`].
    SetState(String),
    /// On the issue, or on its comment of this id (Linear).
    React {
        comment: Option<String>,
        content: Reaction,
        on: bool,
    },
}

/// A string field, empty when absent.
fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

/// Whom `value` names, or nobody.
fn named(value: &Value) -> Vec<String> {
    Some(text(value, "displayName"))
        .filter(|name| !name.is_empty())
        .into_iter()
        .collect()
}

/// `acme`, `acme.atlassian.net` or a page of the site, as the host requests go to.
/// Only `*.atlassian.net` over https: the email and token ride on every request.
pub fn jira_host(site: &str) -> Option<String> {
    let site = site.trim().to_ascii_lowercase();
    let rest = match site.split_once("://") {
        Some(("https", rest)) => rest,
        Some(_) => return None,
        None => &site,
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let name = match host.strip_suffix(".atlassian.net") {
        Some(name) => name,
        None if !host.contains('.') => host,
        None => return None,
    };
    let fine = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    fine.then(|| format!("{name}.atlassian.net"))
}

/// The key in capitals, when `key` reads as `ENG-123`.
fn issue_key(key: &str) -> Option<String> {
    let (project, number) = key.split_once('-')?;
    let fine = project.starts_with(|c: char| c.is_ascii_alphabetic())
        && project
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && number.parse::<u32>().is_ok_and(|n| n > 0)
        && number.bytes().all(|b| b.is_ascii_digit());
    fine.then(|| key.to_ascii_uppercase())
}

/// The address of a tracker issue, taken apart.
struct IssueUrl {
    kind: TrackerKind,
    site: String,
    key: String,
    url: String,
}

/// `https://linear.app/<workspace>/issue/<KEY>[/…]` or
/// `https://<site>.atlassian.net/browse/<KEY>`.
fn parse_issue_url(url: &str) -> Option<IssueUrl> {
    let url = url.trim();
    let rest = url.strip_prefix("https://")?;
    let rest = rest.split(['?', '#']).next()?;
    let mut parts = rest.split('/');
    let host = parts.next()?.to_ascii_lowercase();
    let (kind, site, key) = if host == "linear.app" {
        let workspace = parts.next()?.to_ascii_lowercase();
        (parts.next()? == "issue").then_some(())?;
        (TrackerKind::Linear, workspace, parts.next()?)
    } else {
        let site = jira_host(&host)?;
        (parts.next()? == "browse").then_some(())?;
        (TrackerKind::Jira, site, parts.next()?)
    };
    let key = issue_key(key)?;
    let url = match kind {
        TrackerKind::Linear => format!("https://linear.app/{site}/issue/{key}"),
        TrackerKind::Jira => format!("https://{site}/browse/{key}"),
    };
    Some(IssueUrl {
        kind,
        site,
        key,
        url,
    })
}

/// The key a link to a tracker issue names.
pub fn tracker_url_key(url: &str) -> Option<String> {
    parse_issue_url(url).map(|link| link.key)
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

/// The credential with its spaces cut and its parts checked.
fn checked(kind: TrackerKind, credential: &TrackerCredential) -> Result<TrackerCredential> {
    let token = credential.token.trim().to_owned();
    if token.is_empty() {
        return Err(invalid("Enter the key."));
    }
    if token.len() > 2000 || token.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid("The key has characters that can't be sent."));
    }
    let (mut site, mut email) = (String::new(), String::new());
    if kind == TrackerKind::Jira {
        site = jira_host(&credential.site)
            .ok_or_else(|| invalid("Enter the Jira site as yourteam.atlassian.net."))?;
        email = credential.email.trim().to_owned();
        if !email.contains('@') || email.contains(|c: char| c == ':' || c.is_control()) {
            return Err(invalid("Enter the Jira account's email."));
        }
    }
    Ok(TrackerCredential {
        token,
        site,
        email,
        cancelled: credential.cancelled.clone(),
    })
}

fn who(kind: TrackerKind, credential: &TrackerCredential) -> Result<Who> {
    match kind {
        TrackerKind::Linear => linear::who(&credential.token),
        TrackerKind::Jira => jira::who(&jira::Site {
            site: &credential.site,
            email: &credential.email,
            token: &credential.token,
        }),
    }
    .map_err(Error::Invalid)
}

fn secret_scope(id: &str) -> String {
    format!("tracker/{id}")
}

impl Engine {
    fn tracker_state(&self) -> Result<State> {
        let Some(json) = self.inner.store.get_setting(STATE_KEY)? else {
            return Ok(State::default());
        };
        serde_json::from_str(&json)
            .map_err(|e| invalid(format!("Couldn't read the issue tracker accounts: {e}")))
    }

    fn save_tracker_state(&self, state: &State) -> Result<()> {
        let json = serde_json::to_string(state)
            .map_err(|e| invalid(format!("Couldn't save the issue tracker accounts: {e}")))?;
        self.inner.store.set_setting(STATE_KEY, &json)?;
        Ok(())
    }

    /// The connected accounts, oldest first.
    pub fn tracker_accounts(&self) -> Result<Vec<TrackerAccount>> {
        Ok(self.tracker_state()?.accounts)
    }

    fn tracker_account(&self, id: &str) -> Result<TrackerAccount> {
        self.tracker_accounts()?
            .into_iter()
            .find(|account| account.id == id)
            .ok_or_else(|| invalid("This issue tracker account is not connected any more."))
    }

    /// Asks the tracker who the key belongs to and saves it only when it answers.
    /// `replace` gives an account a new key.
    pub fn connect_tracker(
        &self,
        kind: TrackerKind,
        credential: &TrackerCredential,
        replace: Option<&str>,
    ) -> Result<TrackerAccount> {
        let credential = checked(kind, credential)?;
        // Asked before the lock, so a slow answer holds nothing up.
        let who = who(kind, &credential)?;
        let _writing = self.secrets_write();
        if credential.cancelled.load(Ordering::SeqCst) {
            return Err(invalid("Connecting was cancelled."));
        }
        let mut state = self.tracker_state()?;
        let old = match replace {
            Some(id) => Some(
                state
                    .accounts
                    .iter()
                    .position(|account| account.id == id && account.kind == kind)
                    .ok_or_else(|| {
                        invalid("This issue tracker account is not connected any more.")
                    })?,
            ),
            None => None,
        };
        let held = state.accounts.iter().enumerate().any(|(ix, account)| {
            Some(ix) != old
                && account.kind == kind
                && account.site == who.site
                && account.user == who.user
        });
        if held {
            return Err(invalid("This account is already connected."));
        }
        let id = match old {
            Some(ix) => state.accounts[ix].id.clone(),
            None => uuid::Uuid::now_v7().simple().to_string(),
        };
        let before = old.map_or_else(Vec::new, |ix| state.accounts[ix].secret.clone());
        let scope = secret_scope(&id);
        let token = EnvVar {
            name: "token".to_owned(),
            value: credential.token,
            sensitive: true,
            ..EnvVar::default()
        };
        let secret = self.store_vars(&scope, VarKind::Env, &before, vec![token])?;
        // Writing may wait for the user (a keychain prompt), who can give up meanwhile.
        if credential.cancelled.load(Ordering::SeqCst) {
            self.drop_secrets(&scope, &secret, &before);
            return Err(invalid("Connecting was cancelled."));
        }
        let account = TrackerAccount {
            id,
            kind,
            name: who.name,
            user: who.user,
            site: who.site,
            email: credential.email,
            secret: secret.clone(),
        };
        match old {
            Some(ix) => state.accounts[ix] = account.clone(),
            None => state.accounts.push(account.clone()),
        }
        if let Err(error) = self.save_tracker_state(&state) {
            self.drop_secrets(&scope, &secret, &before);
            return Err(error);
        }
        self.drop_secrets(&scope, &before, &secret);
        Ok(account)
    }

    /// Removes an account, its key and every project's binding to it.
    pub fn disconnect_tracker(&self, id: &str) -> Result<()> {
        let _writing = self.secrets_write();
        let mut state = self.tracker_state()?;
        let Some(ix) = state.accounts.iter().position(|account| account.id == id) else {
            return Ok(());
        };
        // The key goes first: an account whose key stays behind stays listed.
        self.delete_secrets(&secret_scope(id), &state.accounts[ix].secret)?;
        state.accounts.remove(ix);
        state.bindings.retain(|_, binding| binding.account != id);
        self.save_tracker_state(&state)
    }

    /// The key of `account`. Only for a request: never save or log it.
    fn tracker_key(&self, account: &TrackerAccount) -> Result<String> {
        let rows = self.load_vars(&secret_scope(&account.id), &account.secret)?;
        rows.into_iter()
            .next()
            .map(|(_, value)| value)
            .ok_or_else(|| invalid("This account has no saved key. Connect it again."))
    }

    /// Runs `call` with the account and its key.
    fn with_tracker<T>(
        &self,
        id: &str,
        call: impl FnOnce(&TrackerAccount, &str) -> std::result::Result<T, String>,
    ) -> Result<T> {
        let account = self.tracker_account(id)?;
        let key = self.tracker_key(&account)?;
        call(&account, &key).map_err(Error::Invalid)
    }

    /// The teams or projects the account reaches.
    pub fn tracker_scopes(&self, account: &str) -> Result<Vec<TrackerScope>> {
        self.with_tracker(account, |account, key| match account.kind {
            TrackerKind::Linear => linear::teams(key),
            TrackerKind::Jira => jira::projects(&site_of(account, key)),
        })
    }

    pub fn tracker_binding(&self, project: &ProjectId) -> Result<Option<TrackerBinding>> {
        Ok(self.tracker_state()?.bindings.remove(project.as_str()))
    }

    /// Makes the project read `scopes` of `account`, in place of what it read
    /// before. No scope unbinds that account.
    pub fn bind_tracker(
        &self,
        project: &ProjectId,
        account: &str,
        scopes: Vec<String>,
    ) -> Result<()> {
        let _writing = self.secrets_write();
        let mut state = self.tracker_state()?;
        if !state.accounts.iter().any(|each| each.id == account) {
            return Err(invalid(
                "This issue tracker account is not connected any more.",
            ));
        }
        let fine = |key: &String| {
            !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        };
        if let Some(wrong) = scopes.iter().find(|key| !fine(key)) {
            return Err(invalid(format!("`{wrong}` is not a team or project key.")));
        }
        let key = project.as_str().to_owned();
        if !scopes.is_empty() {
            let account = account.to_owned();
            state
                .bindings
                .insert(key, TrackerBinding { account, scopes });
        } else if state
            .bindings
            .get(&key)
            .is_some_and(|b| b.account == account)
        {
            state.bindings.remove(&key);
        }
        self.save_tracker_state(&state)
    }

    /// The issues of the teams or projects `project` reads; none when it reads none.
    pub fn tracker_issues(
        &self,
        project: &ProjectId,
        state: IssueState,
        query: &str,
        filter: &IssueFilter,
        limit: usize,
    ) -> Result<Vec<TrackerIssue>> {
        let Some(binding) = self.tracker_binding(project)? else {
            return Ok(Vec::new());
        };
        let query = query.trim();
        let scopes = &binding.scopes;
        self.with_tracker(&binding.account, |account, key| match account.kind {
            TrackerKind::Linear => {
                linear::list(key, &account.id, scopes, state, query, filter, limit)
            }
            TrackerKind::Jira => jira::list(
                &site_of(account, key),
                &account.id,
                scopes,
                state,
                query,
                filter,
                limit,
            ),
        })
    }

    /// Issue `key` with its conversation.
    pub fn tracker_issue(&self, account: &str, key: &str) -> Result<TrackerIssueDetail> {
        let key = issue_key(key).ok_or_else(|| invalid("That is not an issue key."))?;
        self.with_tracker(account, |account, secret| match account.kind {
            TrackerKind::Linear => linear::detail(secret, &account.id, &key),
            TrackerKind::Jira => jira::detail(&site_of(account, secret), &account.id, &key),
        })
    }

    /// Reads issue `key` again and refuses an edit that would overwrite a newer one.
    /// True when the tracker already holds what is being sent: an earlier save whose
    /// answer was lost, so there is nothing left to write.
    fn check_tracker_edit(&self, account: &str, key: &str, action: &TrackerAction) -> Result<bool> {
        let TrackerAction::Edit {
            title,
            body,
            was_title,
            was_body,
        } = action
        else {
            return Ok(false);
        };
        let now = self.tracker_issue(account, key)?;
        let jira = now.info.kind == TrackerKind::Jira;
        // Jira hands Markdown back in its own words.
        let holds = |sent: &String| {
            now.body == *sent || jira && now.body == adf::to_markdown(&adf::from_markdown(sent))
        };
        let why = if now.info.title != *was_title || now.body != *was_body {
            if now.info.title == *title && body.as_ref().is_none_or(holds) {
                return Ok(true);
            }
            "This issue was changed since you started editing"
        } else if body.is_some() && !now.body_editable {
            "The description now has formatting Perihelion can't write back"
        } else {
            return Ok(false);
        };
        Err(invalid(format!(
            "{why}, so nothing was saved. Copy what you want to keep, then Cancel and Edit again."
        )))
    }

    /// Applies `action` to issue `key`. Never retried.
    pub fn change_tracker_issue(
        &self,
        account: &str,
        key: &str,
        action: &TrackerAction,
    ) -> Result<()> {
        let key = issue_key(key).ok_or_else(|| invalid("That is not an issue key."))?;
        match action {
            TrackerAction::Comment { body, .. } if body.trim().is_empty() => {
                return Err(invalid("empty comment"));
            }
            TrackerAction::Edit { title, .. } if title.trim().is_empty() => {
                return Err(invalid("empty title"));
            }
            _ => {}
        }
        if self.check_tracker_edit(account, &key, action)? {
            return Ok(());
        }
        self.with_tracker(account, |account, secret| match account.kind {
            TrackerKind::Linear => linear::change(secret, &key, action),
            TrackerKind::Jira => jira::change(&site_of(account, secret), &key, action),
        })
    }

    /// The account and key a pasted issue address names, when its workspace or site
    /// is connected. Of several such accounts, the one `project` reads.
    pub fn tracker_of_url(
        &self,
        url: &str,
        project: Option<&ProjectId>,
    ) -> Option<(String, String)> {
        let link = parse_issue_url(url)?;
        let state = self.tracker_state().ok()?;
        let bound = project.and_then(|project| state.bindings.get(project.as_str()));
        let mut reaching = state.accounts.iter().filter(|account| {
            account.kind == link.kind && account.site.eq_ignore_ascii_case(&link.site)
        });
        let first = reaching.clone().next()?;
        let account = reaching
            .find(|account| bound.is_some_and(|bound| bound.account == account.id))
            .unwrap_or(first);
        Some((account.id.clone(), link.key))
    }

    /// Links the tracker issue at `input` to the chat; `None` when `input` is not the
    /// address of one.
    pub(crate) fn link_tracker_issue(
        &self,
        thread_id: &ThreadId,
        input: &str,
        title: &str,
    ) -> Option<Result<LinkedItem>> {
        let link = parse_issue_url(input)?;
        if self.tracker_of_url(input, None).is_none() {
            let name = link.kind.name();
            return Some(Err(invalid(format!(
                "Connect {name} for {} in Settings to link this issue.",
                link.site
            ))));
        }
        let number = link.key.rsplit('-').next()?.parse().ok()?;
        let item = LinkedItem {
            url: link.url,
            number,
            issue: true,
            title: title.trim().to_owned(),
        };
        Some(self.add_item(thread_id, item, true))
    }

    /// Creates a thread for issue `key` in `project` and returns it with the prompt
    /// to send, as [`Engine::start_issue_thread`] does for GitHub and GitLab.
    pub fn start_tracker_thread(
        &self,
        project: &ProjectId,
        account: &str,
        key: &str,
    ) -> Result<(Thread, String)> {
        let detail = self.tracker_issue(account, key)?;
        let isolation = self.default_isolation(project);
        let info = &detail.info;
        let title = format!("{} {}", info.key, info.title.trim());
        let thread = self.create_thread(project, &title, isolation)?;
        if let Some(Err(error)) = self.link_tracker_issue(&thread.id, &info.url, &info.title) {
            log::warn!("couldn't link {} to {}: {error}", info.url, thread.id);
        }
        let reference = format!("{} issue {}", info.kind.name(), info.key);
        let prompt = work_prompt(
            &reference,
            &info.url,
            &info.title,
            &info.labels,
            &detail.body,
        );
        Ok((thread, prompt))
    }
}

fn site_of<'a>(account: &'a TrackerAccount, token: &'a str) -> jira::Site<'a> {
    jira::Site {
        site: &account.site,
        email: &account.email,
        token,
    }
}
