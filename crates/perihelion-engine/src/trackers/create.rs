//! Filing an issue in a Linear team or Jira project, and which teams, projects and
//! issues the agent of a project may reach.

use super::*;

/// The key and web address of a filed issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedIssue {
    pub key: String,
    pub url: String,
}

/// Why filing failed, saying so when the issue may exist all the same.
fn filing_failed(service: &str, refused: http::Refused) -> Error {
    match refused.status {
        0 | 500.. => invalid(format!(
            "{} Perihelion couldn't tell whether the issue was filed, so check {service} \
             before filing it again.",
            refused.message
        )),
        _ => invalid(refused.message),
    }
}

impl Engine {
    /// Files `issue` in the team or project `scope` of `account`, which `project` must still
    /// read when the create request goes out. Never retried.
    pub fn create_tracker_issue(
        &self,
        project: &ProjectId,
        account: &str,
        scope: &str,
        issue: &NewIssue,
    ) -> Result<CreatedIssue> {
        issue.check()?;
        let account = self.tracker_account(account)?;
        let key = self.tracker_key(&account)?;
        check_scope_key(scope)?;
        // Whatever fails before the create request is a plain refusal: nothing was filed.
        let made = match account.kind {
            TrackerKind::Linear => {
                let variables = linear::new_issue(&key, scope, issue).map_err(invalid)?;
                self.still_tracks(project, &account, scope)?;
                linear::create(&key, &variables)
            }
            TrackerKind::Jira => {
                let site = site_of(&account, &key);
                let body = jira::new_issue(&site, scope, issue).map_err(invalid)?;
                self.still_tracks(project, &account, scope)?;
                jira::create(&site, &body)
            }
        };
        let (key, url) = made.map_err(|refused| filing_failed(account.kind.name(), refused))?;
        Ok(CreatedIssue { key, url })
    }

    /// Asked last: the binding may have changed while a form stood open or a read ran.
    fn still_tracks(
        &self,
        project: &ProjectId,
        account: &TrackerAccount,
        scope: &str,
    ) -> Result<()> {
        let tracks = self.tracker_binding(project)?.is_some_and(|binding| {
            binding.account == account.id && binding.scopes.iter().any(|each| each == scope)
        });
        tracks.then_some(()).ok_or_else(|| {
            invalid(format!(
                "This project does not track {} {} {scope} any more, so nothing was filed.",
                account.kind.name(),
                account.kind.scope_noun(),
            ))
        })
    }

    /// The labels and people a team or project offers.
    pub fn tracker_choices(&self, account: &str, scope: &str) -> Result<IssueChoices> {
        check_scope_key(scope)?;
        self.with_tracker(account, |account, key| match account.kind {
            TrackerKind::Linear => linear::choices(key, scope),
            TrackerKind::Jira => jira::choices(&site_of(account, key), scope),
        })
    }

    /// The account bound to `project` and the key of its issue named by `key` or `url`,
    /// refused when the issue is outside the bound teams or projects.
    pub(crate) fn bound_tracker_issue(
        &self,
        project: &ProjectId,
        key: Option<&str>,
        url: Option<&str>,
    ) -> Result<(String, TrackerIssueDetail)> {
        let state = self.tracker_state()?;
        let binding = state.bindings.get(project.as_str());
        let account = binding.and_then(|b| state.accounts.iter().find(|a| a.id == b.account));
        let (Some(binding), Some(account)) = (binding, account) else {
            return Err(invalid(
                "This project reads no Linear team or Jira project.",
            ));
        };
        let refused = |key: &str| {
            invalid(format!(
                "This project does not track {key}. Its {} {}s: {}.",
                account.kind.name(),
                account.kind.scope_noun(),
                binding.scopes.join(", ")
            ))
        };
        let key = match url {
            Some(url) => {
                let link = parse_issue_url(url)
                    .ok_or_else(|| invalid("url is not an issue's web address"))?;
                if link.kind != account.kind || !link.site.eq_ignore_ascii_case(&account.site) {
                    return Err(refused(&link.key));
                }
                link.key
            }
            None => issue_key(key.unwrap_or_default().trim())
                .ok_or_else(|| invalid("That is not an issue key."))?,
        };
        let within = |key: &str| {
            key.split_once('-')
                .is_some_and(|(of, _)| binding.scopes.iter().any(|s| s.eq_ignore_ascii_case(of)))
        };
        if !within(&key) {
            return Err(refused(&key));
        }
        let detail = self.tracker_issue(&binding.account, &key)?;
        // A moved issue answers to its old key from wherever it is now.
        if !within(&detail.info.key) {
            return Err(refused(&detail.info.key));
        }
        Ok((binding.account.clone(), detail))
    }
}

/// A team or project key goes into addresses and queries.
fn check_scope_key(scope: &str) -> Result<()> {
    let fine = !scope.is_empty()
        && scope
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    fine.then_some(())
        .ok_or_else(|| invalid(format!("`{scope}` is not a team or project key.")))
}
