//! Forgejo and Gitea, through `fj`'s saved token or, without one for the server, `gt api`.
//! The rules for which of the two, for several servers and for a server under a path are
//! T3 Code's.
//!
//! With `fj` the token is read from `fj`'s own file and goes to `curl` on its stdin, to the
//! server it was saved for and no other. `gt` keeps its token to itself. Nothing that writes
//! is sent twice.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::forge::HostSignIn;
use crate::forge::{Forge, NewPull, unsupported};
use crate::git::Git;
use crate::http::{self, Auth, Reply};
use crate::issues::{
    IssueAction, IssueChoices, IssueComment, IssueDetail, IssueFacts, IssueFilter, IssueInfo,
    IssueState, Mine, Person,
};
use crate::pr::{CliOutput, PrHost, PullRequestInfo, opt_str, run_cli, run_cli_input, run_cli_raw};
use crate::pr_actions::{PrAction, encode};
use crate::pr_activity::{PrActivity, PrNote, PrReview, PrThread};
use crate::pr_detail::{
    CheckStatus, ChecksState, DetailCheck, MergeMethod, Mergeability, PrCommit, PrDetail, PrLabel,
    PrState, RepoId, ReviewOutcome, Reviewer, checks_state,
};
use crate::pr_diff::PrDiff;
use crate::pr_list::PrRow;
use crate::pr_review::{Posted, ReviewResult, ReviewSubmission, Verdict};
use crate::publish::NewRepository;
use crate::reactions::{IssueReactions, Reactable, Reaction, ReactionCount};
use crate::{Assignee, Error, NewIssue, Result};

/// The most one page holds on a server as it is set up.
const PAGE: usize = 50;
/// shortcut: 500 comments, reviews or labels; raise it if a busier one turns up.
const PAGES: usize = 10;
/// Line comments are read review by review, and reactions comment by comment.
const EACH: usize = 50;
/// How long the sign-ins found are believed.
const FRESH: Duration = Duration::from_secs(30);
/// The titles Forgejo and Gitea take as a draft.
const WIP: [&str; 2] = ["WIP:", "[WIP]"];

pub(crate) struct Forgejo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cli {
    Fj,
    Gt,
}

/// One sign-in of `fj` or `gt`.
#[derive(Clone, Debug)]
struct Login {
    cli: Cli,
    /// The server's web address, with its mount path, without a final slash.
    url: String,
    /// The account; `fj` does not say it.
    user: String,
    active: bool,
    /// Other names an `ssh` remote may use.
    ssh: Vec<String>,
    /// The server's name in `fj`'s file.
    key: String,
}

/// The sign-ins last found. The lock is never held while a program runs.
struct Found {
    /// Goes up when the settings change, so that a scan started before is not kept.
    round: u64,
    /// When they were read; `None` once they must be read again.
    at: Option<Instant>,
    logins: Vec<Login>,
}

static FOUND: Mutex<Found> = Mutex::new(Found {
    round: 0,
    at: None,
    logins: Vec::new(),
});

fn found() -> std::sync::MutexGuard<'static, Found> {
    FOUND.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The next use reads the sign-ins again; until then the old ones still name their servers.
pub(crate) fn forget_logins() {
    let mut found = found();
    found.round += 1;
    found.at = None;
}

/// `domain` and mount path of a server address.
fn address(url: &str) -> (&str, &str) {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split_once('/').map_or((rest, ""), |(domain, mount)| {
        (domain, mount.trim_matches('/'))
    })
}

/// The two places `fj` keeps its file, new and old.
fn fj_files() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    if cfg!(target_os = "macos") {
        ["forgejo-cli.forgejo-cli", "Cyborus.forgejo-cli"]
            .iter()
            .map(|name| {
                home.join("Library/Application Support")
                    .join(name)
                    .join("keys.json")
            })
            .collect()
    } else {
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"));
        vec![data.join("forgejo-cli/keys.json")]
    }
}

/// `fj`'s file, `Null` without one.
fn fj_keys() -> Result<Value> {
    for path in fj_files() {
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                // The parser's own words could quote the file.
                return serde_json::from_str(&text).map_err(|_| {
                    Error::InvalidInput(
                        "`fj`'s saved sign-ins can't be read. Sign in again with `fj`.".to_owned(),
                    )
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(Error::Io(error)),
        }
    }
    Ok(Value::Null)
}

fn fj_logins() -> Vec<Login> {
    let keys = fj_keys().unwrap_or_else(|error| {
        log::warn!("{error}");
        Value::Null
    });
    let aliases = keys["aliases"].as_object();
    keys["hosts"]
        .as_object()
        .into_iter()
        .flatten()
        // `fj` loses a mount path when it renews a sign-in, so `gt` is what reaches one.
        .filter(|(host, _)| !host.contains('/'))
        .map(|(host, _)| Login {
            cli: Cli::Fj,
            url: format!("https://{host}"),
            user: String::new(),
            active: false,
            ssh: aliases
                .into_iter()
                .flatten()
                .filter(|(_, to)| to.as_str() == Some(host))
                .map(|(alias, _)| alias.clone())
                .collect(),
            key: host.clone(),
        })
        .collect()
}

/// `gt auth status --json`; empty when `gt` is missing or is another program of that name.
fn gt_logins(dir: &Path) -> Vec<Login> {
    let args = ["auth", "status", "--json", "host,user,active"].map(str::to_owned);
    let Some(out) = run_cli(dir, "gt", &args)
        .ok()
        .flatten()
        .filter(|out| out.code == Some(0))
    else {
        return Vec::new();
    };
    let rows: Vec<Value> = serde_json::from_str(&out.stdout).unwrap_or_default();
    rows.iter()
        .map(|row| {
            let url = opt_str(row, "host").trim_end_matches('/').to_owned();
            let ssh_args = ["config", "get", "ssh_host", "--host", &url].map(str::to_owned);
            let ssh = run_cli(dir, "gt", &ssh_args)
                .ok()
                .flatten()
                .filter(|out| out.code == Some(0) && !out.stdout.is_empty())
                .map(|out| out.stdout);
            Login {
                cli: Cli::Gt,
                user: opt_str(row, "user"),
                active: row["active"] == true,
                ssh: ssh.into_iter().collect(),
                key: String::new(),
                url,
            }
        })
        // Nothing that would read as a flag of `gt`, or as another address.
        .filter(|login| {
            (login.url.starts_with("https://") || login.url.starts_with("http://"))
                && !login.user.starts_with('-')
        })
        .collect()
}

/// Every sign-in of both programs, asked at most every [`FRESH`]. It runs them, so only call
/// it off the UI thread.
fn logins() -> Vec<Login> {
    if crate::forge::is_off(PrHost::Forgejo) {
        return Vec::new();
    }
    let round = {
        let found = found();
        if found.at.is_some_and(|at| at.elapsed() < FRESH) {
            return found.logins.clone();
        }
        found.round
    };
    let mut all = fj_logins();
    all.extend(gt_logins(&std::env::temp_dir()));
    let mut found = found();
    if found.round == round {
        found.at = Some(Instant::now());
        found.logins = all.clone();
    }
    all
}

/// The sign-ins already found: nothing is run, so text can be read on the UI thread.
fn known_logins() -> Vec<Login> {
    if crate::forge::is_off(PrHost::Forgejo) {
        return Vec::new();
    }
    found().logins.clone()
}

/// Reads the sign-ins again if they are old. Nothing before the app has said what Settings hold.
pub(crate) fn refresh_logins() {
    if crate::forge::source_hosts().is_some() {
        logins();
    }
}

/// Who `fj` and `gt` are signed in as, for Settings.
pub(crate) fn sign_in() -> HostSignIn {
    let mut accounts: Vec<String> = logins()
        .into_iter()
        .map(|login| {
            let server = login.url.split_once("://").map_or("", |(_, rest)| rest);
            if login.user.is_empty() {
                server.to_owned()
            } else {
                format!("{} on {server}", login.user)
            }
        })
        .collect();
    accounts.sort();
    accounts.dedup();
    if !accounts.is_empty() {
        HostSignIn::SignedIn(accounts)
    } else if installed("fj") || installed("gt") {
        HostSignIn::SignedOut
    } else {
        HostSignIn::Missing
    }
}

/// Whether a sign-in names the server `domain`.
pub(crate) fn knows_server(domain: &str) -> bool {
    known_logins()
        .iter()
        .any(|login| address(&login.url).0.eq_ignore_ascii_case(domain))
}

/// The web host an `ssh` remote's `host` stands for, by the sign-ins' `ssh` names.
pub(crate) fn web_host_of_ssh(host: &str) -> Option<String> {
    crate::forge::source_hosts()?;
    let logins = known_logins();
    logins
        .iter()
        .find(|login| login.ssh.iter().any(|name| name.eq_ignore_ascii_case(host)))
        .map(|login| address(&login.url).0.to_owned())
}

/// Whether the program is there at all.
fn installed(program: &str) -> bool {
    run_cli(&std::env::temp_dir(), program, &["version".to_owned()]).is_ok_and(|out| out.is_some())
}

/// The sign-in that serves `repo`, and `owner/name` below its mount path.
fn choose(logins: &[Login], repo: &RepoId, fj: bool) -> Result<(Login, String)> {
    let path = repo.path.trim_matches('/');
    let mut matches: Vec<(&Login, &str)> = logins
        .iter()
        .filter_map(|login| {
            let (domain, mount) = address(&login.url);
            let rest = if mount.is_empty() {
                path
            } else {
                path.strip_prefix(mount)?.strip_prefix('/')?
            };
            domain
                .eq_ignore_ascii_case(&repo.domain)
                .then_some((login, rest))
        })
        .filter(|(_, rest)| rest.split('/').count() == 2)
        .collect();
    // The server mounted deepest owns the address.
    let depth = |login: &Login| address(&login.url).1.len();
    let deepest = matches.iter().map(|(login, _)| depth(login)).max();
    matches.retain(|(login, _)| Some(depth(login)) == deepest);
    // `fj` first, `gt` when `fj` has no sign-in for this server or is not installed.
    if fj && matches.iter().any(|(login, _)| login.cli == Cli::Fj) {
        matches.retain(|(login, _)| login.cli == Cli::Fj);
    } else {
        matches.retain(|(login, _)| login.cli == Cli::Gt);
    }
    let one = match matches.as_slice() {
        [one] => Some(*one),
        many => many.iter().find(|(login, _)| login.active).copied(),
    };
    one.map(|(login, rest)| (login.clone(), rest.to_owned()))
        .ok_or_else(|| {
            Error::InvalidInput(format!(
                "No sign-in matches {}. Sign in with `fj --host https://{} auth add-token`, or \
                 `gt auth login --host https://{}` (also for a server under a path).",
                repo.slug(),
                repo.domain,
                repo.domain
            ))
        })
}

/// Whether a remote of `dir` reaches `domain` over plain HTTP, which only then is used.
fn over_http(dir: &Path, domain: &str) -> bool {
    Git::new(dir, ["config", "--get-regexp", "^remote\\..*\\.url$"])
        .allow_exit(1)
        .run()
        .is_ok_and(|out| {
            out.text().lines().any(|line| {
                line.split_once(' ').is_some_and(|(_, url)| {
                    url.strip_prefix("http://").is_some_and(|rest| {
                        let authority = rest.split('/').next().unwrap_or_default();
                        authority
                            .rsplit_once('@')
                            .map_or(authority, |(_, host)| host)
                            .eq_ignore_ascii_case(domain)
                    })
                })
            })
        })
}

/// One repository on one server, with what reaches it.
struct Server<'a> {
    dir: &'a Path,
    login: Login,
    /// The server's web address.
    base: String,
    /// `repos/owner/name`.
    repo: String,
    /// `fj`'s token; `gt` needs none.
    token: String,
}

/// `fj`'s token for `key`. A sign-in through the browser expires, and `fj` renews it.
fn fj_token(key: &str, url: &str) -> Result<String> {
    if fj_keys()?["hosts"][key]["type"] == "OAuth" {
        let args = ["--host", url, "whoami"].map(str::to_owned);
        run_cli(&std::env::temp_dir(), "fj", &args)?;
    }
    fj_keys()?["hosts"][key]["token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            Error::InvalidInput(format!(
                "`fj` has no sign-in for {url}. Run `fj --host {url} auth add-token`."
            ))
        })
}

fn open<'a>(dir: &'a Path, id: &RepoId) -> Result<Server<'a>> {
    if crate::forge::is_off(PrHost::Forgejo) {
        return Err(unsupported(
            "Forgejo / Gitea is switched off in Settings \u{2192} Source control.",
        ));
    }
    let logins = logins();
    let fj = logins.iter().any(|login| login.cli == Cli::Fj) && installed("fj");
    let (login, path) = choose(&logins, id, fj)?;
    let safe = |part: &str| !part.is_empty() && part != "." && part != "..";
    if !path.split('/').all(safe) {
        return Err(unsupported("That is not a repository."));
    }
    let base = match login.cli {
        Cli::Fj if over_http(dir, &id.domain) => format!("http://{}", id.domain),
        _ => login.url.clone(),
    };
    let token = match login.cli {
        Cli::Fj => fj_token(&login.key, &base)?,
        Cli::Gt => String::new(),
    };
    let path: Vec<String> = path.split('/').map(encode).collect();
    Ok(Server {
        dir,
        login,
        base,
        repo: format!("repos/{}", path.join("/")),
        token,
    })
}

/// The status and `Link` header `gt api --include` prints on stderr.
fn gt_reply(out: CliOutput) -> Reply {
    let status = out
        .stderr
        .lines()
        .filter(|line| line.starts_with("HTTP/"))
        .filter_map(|line| line.split_whitespace().nth(1)?.parse().ok())
        .next_back()
        // Exit code 4 without an answer: `gt` has no usable sign-in.
        .unwrap_or(if out.code == Some(4) { 401 } else { 0 });
    let link = out
        .stderr
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("link")
                .then(|| value.trim().to_owned())
        })
        .unwrap_or_default();
    // A failed exit after a 2xx means the answer did not arrive whole.
    let status = match status {
        200..300 if out.code != Some(0) => 0,
        status => status,
    };
    Reply {
        status,
        body: out.stdout,
        link,
        location: String::new(),
        user: String::new(),
        log_steps: String::new(),
    }
}

impl Server<'_> {
    /// One request. The answer may be a refusal; only a lost one is an error here.
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Reply> {
        let url = format!("{}/api/v1/{path}", self.base);
        let body = body.map(Value::to_string);
        let write = method != "GET";
        let lost = |why: String| {
            if write {
                Error::Unsure(format!(
                    "{why} Perihelion couldn't tell whether the change was made, so look at {} \
                     before you try again.",
                    self.base
                ))
            } else {
                Error::InvalidInput(why)
            }
        };
        let reply = match self.login.cli {
            Cli::Fj => {
                match http::request(
                    method,
                    &url,
                    Auth::Token(&self.token),
                    "application/json",
                    body.as_deref(),
                )? {
                    Ok(reply) => reply,
                    Err(none) if none.sent => return Err(lost(none.message)),
                    Err(none) => return Err(Error::InvalidInput(none.message)),
                }
            }
            Cli::Gt => {
                let mut args: Vec<String> = [
                    "api",
                    "--include",
                    "--host",
                    &self.login.url,
                    "--method",
                    method,
                ]
                .map(str::to_owned)
                .into();
                if !self.login.user.is_empty() {
                    args.extend(["--user".to_owned(), self.login.user.clone()]);
                }
                if body.is_some() {
                    args.extend(["--input".to_owned(), "-".to_owned()]);
                }
                args.push(url);
                let out = match &body {
                    // A diff's trailing spaces are lines, so nothing is trimmed off a read.
                    None => run_cli_raw(self.dir, "gt", &args),
                    Some(body) => run_cli_input(
                        self.dir,
                        "gt",
                        &args,
                        Some(body.clone()),
                        crate::git::NETWORK_TIMEOUT,
                    ),
                };
                match out {
                    Ok(Some(out)) => gt_reply(out),
                    Ok(None) => {
                        return Err(unsupported(
                            "`gt` isn't installed. Install the Gitea CLI 2.0 or later.",
                        ));
                    }
                    Err(error) => return Err(lost(error.to_string())),
                }
            }
        };
        if reply.status == 0 || reply.status >= 500 {
            return Err(lost(format!(
                "The server gave no usable answer (HTTP {}).",
                reply.status
            )));
        }
        Ok(reply)
    }

    /// Why the host turned a request down, without the token should it quote it.
    fn refusal(&self, reply: &Reply) -> Error {
        let said = serde_json::from_str::<Value>(&reply.body)
            .ok()
            .map(|v| opt_str(&v, "message"))
            .unwrap_or_default();
        let said = match self.token.as_str() {
            "" => said,
            token => said.replace(token, "***"),
        };
        let said: String = said.chars().take(300).collect();
        let why = match reply.status {
            301 | 302 | 303 | 307 | 308 => {
                "answered with a redirect, which Perihelion does not follow"
            }
            401 => "did not accept the sign-in",
            403 => "does not allow this",
            404 => "has nothing at that address",
            405 => "does not allow this now",
            409 => "says it changed in the meantime",
            429 => "is rate limiting",
            _ => "refused the request",
        };
        let detail = match said.as_str() {
            "" => String::new(),
            said => format!(": {said}"),
        };
        Error::InvalidInput(format!(
            "{} {why} (HTTP {}){detail}",
            self.base, reply.status
        ))
    }

    fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Reply> {
        let reply = self.call(method, path, body)?;
        match reply.status {
            200..300 => Ok(reply),
            _ => Err(self.refusal(&reply)),
        }
    }

    fn value(&self, reply: &Reply) -> Result<Value> {
        serde_json::from_str(&reply.body)
            .map_err(|_| Error::Parse(format!("{} sent an answer that isn't JSON", self.base)))
    }

    fn get(&self, path: &str) -> Result<Value> {
        let reply = self.send("GET", path, None)?;
        self.value(&reply)
    }

    /// [`get`](Self::get), `None` when there is nothing there.
    fn find(&self, path: &str) -> Result<Option<Value>> {
        let reply = self.call("GET", path, None)?;
        match reply.status {
            404 => Ok(None),
            200..300 => self.value(&reply).map(Some),
            _ => Err(self.refusal(&reply)),
        }
    }

    /// Writes and reads nothing from the answer.
    fn write(&self, method: &str, path: &str, body: Option<Value>) -> Result<()> {
        self.send(method, path, body.as_ref()).map(drop)
    }

    /// Page `n` of a list, and whether there is another.
    fn page(&self, path: &str, n: usize) -> Result<(Vec<Value>, bool)> {
        let join = if path.contains('?') { '&' } else { '?' };
        let reply = self.send("GET", &format!("{path}{join}limit={PAGE}&page={n}"), None)?;
        let rows = match self.value(&reply)? {
            Value::Array(rows) => rows,
            Value::Null => Vec::new(),
            _ => return Err(Error::Parse(format!("{} sent no list", self.base))),
        };
        // A server may hold pages smaller than asked, which only the header says.
        let more = !rows.is_empty() && reply.link.contains("rel=\"next\"");
        Ok((rows, more))
    }

    /// Every page of a list, and whether some were left.
    fn list(&self, path: &str) -> Result<(Vec<Value>, bool)> {
        let mut all = Vec::new();
        for n in 1..=PAGES {
            let (rows, more) = self.page(path, n)?;
            all.extend(rows);
            if !more {
                return Ok((all, false));
            }
        }
        Ok((all, true))
    }

    fn pull(&self, number: u64) -> Result<Value> {
        self.find(&format!("{}/pulls/{number}", self.repo))?
            .ok_or(Error::PrNotFound(number))
    }

    fn me(&self) -> Result<String> {
        Ok(opt_str(&self.get("user")?, "login"))
    }

    /// The repository's labels and its organization's, a name once.
    fn all_labels(&self) -> Result<(Vec<Value>, bool)> {
        let (mut labels, mut more) = self.list(&format!("{}/labels", self.repo))?;
        let owner = self.repo.split('/').nth(1).unwrap_or_default();
        // A person has no organization labels, and a token may not reach them.
        if let Ok((rows, cut)) = self.list(&format!("orgs/{owner}/labels")) {
            for row in rows {
                if !labels.iter().any(|label| label["name"] == row["name"]) {
                    labels.push(row);
                }
            }
            more |= cut;
        }
        Ok((labels, more))
    }

    fn label_ids(&self, names: &[String]) -> Result<Vec<u64>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let (labels, _) = self.all_labels()?;
        names
            .iter()
            .map(|name| {
                labels
                    .iter()
                    .find(|label| opt_str(label, "name") == *name)
                    .and_then(|label| label["id"].as_u64())
                    .ok_or_else(|| Error::InvalidInput(format!("there is no label `{name}`")))
            })
            .collect()
    }
}

fn who(v: &Value) -> String {
    let login = opt_str(&v["user"], "login");
    if login.is_empty() {
        "ghost".to_owned()
    } else {
        login
    }
}

fn num(v: &Value, key: &str) -> u64 {
    v[key].as_u64().unwrap_or(0)
}

fn small(v: &Value, key: &str) -> u32 {
    u32::try_from(num(v, key)).unwrap_or(u32::MAX)
}

fn some(v: &Value, key: &str) -> Option<String> {
    Some(opt_str(v, key)).filter(|text| !text.is_empty())
}

fn rows_of<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}

fn wip(title: &str) -> Option<usize> {
    WIP.iter()
        .find(|prefix| {
            title
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        })
        .map(|prefix| prefix.len())
}

fn is_draft(v: &Value) -> bool {
    v["draft"]
        .as_bool()
        .unwrap_or_else(|| wip(&opt_str(v, "title")).is_some())
}

fn info(v: &Value) -> Result<PullRequestInfo> {
    let number = v["number"]
        .as_u64()
        .ok_or_else(|| Error::Parse("a pull request without a number".to_owned()))?;
    let merged = v["merged"] == true;
    let state = if merged {
        "MERGED"
    } else if v["state"] == "closed" {
        "CLOSED"
    } else {
        "OPEN"
    };
    Ok(PullRequestInfo {
        host: PrHost::Forgejo,
        number,
        title: opt_str(v, "title"),
        url: opt_str(v, "html_url"),
        state: state.to_owned(),
        is_draft: is_draft(v),
        head_branch: opt_str(&v["head"], "ref"),
        base_branch: opt_str(&v["base"], "ref"),
        head_sha: opt_str(&v["head"], "sha"),
        ended_at: some(v, "merged_at")
            .or_else(|| some(v, "closed_at"))
            .unwrap_or_default(),
    })
}

/// Whether the head branch is in the repository the pull request is of.
fn same_repository(v: &Value) -> bool {
    let name = |side: &str| opt_str(&v[side]["repo"], "full_name").to_ascii_lowercase();
    let head = name("head");
    !head.is_empty() && head == name("base")
}

fn labels(v: &Value) -> Vec<(String, String)> {
    rows_of(v, "labels")
        .map(|label| {
            let color = opt_str(label, "color");
            (
                opt_str(label, "name"),
                color.trim_start_matches('#').to_owned(),
            )
        })
        .collect()
}

fn logins_of(v: &Value, key: &str) -> Vec<String> {
    rows_of(v, key)
        .map(|user| opt_str(user, "login"))
        .filter(|login| !login.is_empty())
        .collect()
}

fn check_status(state: &str) -> CheckStatus {
    match state {
        "success" => CheckStatus::Success,
        "failure" | "error" => CheckStatus::Failure,
        "pending" => CheckStatus::Pending,
        "skipped" => CheckStatus::Skipped,
        _ => CheckStatus::Neutral,
    }
}

/// The latest status of each name; `statuses` are newest first.
fn checks(statuses: &[Value]) -> Vec<DetailCheck> {
    let mut checks: Vec<DetailCheck> = Vec::new();
    for status in statuses {
        let name = opt_str(status, "context");
        if checks.iter().any(|check| check.name == name) {
            continue;
        }
        let state = some(status, "status").unwrap_or_else(|| opt_str(status, "state"));
        let link = opt_str(status, "target_url");
        checks.push(DetailCheck {
            status: check_status(&state),
            // A link below the server only is not one the browser can open.
            link: if link.starts_with("http") {
                link
            } else {
                String::new()
            },
            name,
        });
    }
    checks
}

fn outcome(state: &str) -> Option<ReviewOutcome> {
    match state {
        "APPROVED" => Some(ReviewOutcome::Approved),
        "REQUEST_CHANGES" => Some(ReviewOutcome::ChangesRequested),
        "COMMENT" => Some(ReviewOutcome::Commented),
        _ => None,
    }
}

/// Who was asked and what each one's latest verdict is.
fn reviewers(pull: &Value, reviews: &[Value], head: &str) -> Vec<Reviewer> {
    let mut all: Vec<Reviewer> = Vec::new();
    for review in reviews {
        let Some(mut said) = outcome(&opt_str(review, "state")) else {
            continue;
        };
        if review["dismissed"] == true {
            said = ReviewOutcome::Dismissed;
        }
        let login = who(review);
        let stale = some(review, "commit_id").is_some_and(|commit| commit != head);
        match all.iter_mut().find(|r| r.login == login) {
            // A later comment does not take a verdict back.
            Some(held) if said == ReviewOutcome::Commented => {
                if held.outcome == Some(ReviewOutcome::Commented) {
                    held.stale = stale;
                }
            }
            Some(held) => {
                held.outcome = Some(said);
                held.stale = stale;
            }
            None => all.push(Reviewer {
                login,
                outcome: Some(said),
                stale,
            }),
        }
    }
    for login in logins_of(pull, "requested_reviewers") {
        match all.iter_mut().find(|r| r.login == login) {
            // Asked again: the old verdict is of an earlier round.
            Some(held) => held.outcome = None,
            None => all.push(Reviewer {
                login,
                outcome: None,
                stale: false,
            }),
        }
    }
    all
}

fn merge_methods(repo: &Value) -> Vec<MergeMethod> {
    [
        ("allow_merge_commits", MergeMethod::Merge),
        ("allow_squash_merge", MergeMethod::Squash),
        ("allow_rebase", MergeMethod::Rebase),
        ("allow_fast_forward_only_merge", MergeMethod::FastForward),
    ]
    .into_iter()
    .filter(|(key, _)| repo[*key] == true)
    .map(|(_, method)| method)
    .collect()
}

fn method_word(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "merge",
        MergeMethod::Squash => "squash",
        MergeMethod::Rebase => "rebase",
        MergeMethod::FastForward => "fast-forward-only",
    }
}

/// The names Forgejo has for the reactions Perihelion offers.
const REACTIONS: [(Reaction, &str); 8] = [
    (Reaction::ThumbsUp, "+1"),
    (Reaction::ThumbsDown, "-1"),
    (Reaction::Laugh, "laugh"),
    (Reaction::Hooray, "hooray"),
    (Reaction::Confused, "confused"),
    (Reaction::Heart, "heart"),
    (Reaction::Rocket, "rocket"),
    (Reaction::Eyes, "eyes"),
];

fn reactable(id: String, rows: &[Value], me: &str, editable: bool) -> Reactable {
    let mut reactions: Vec<ReactionCount> = Vec::new();
    for row in rows {
        let Some((content, _)) = REACTIONS.iter().find(|(_, name)| row["content"] == *name) else {
            continue;
        };
        let mine = opt_str(&row["user"], "login") == me;
        match reactions.iter_mut().find(|r| r.content == *content) {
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
        id,
        reactions,
        editable,
    }
}

fn note(v: &Value, at: &str) -> PrNote {
    PrNote {
        id: num(v, "id").to_string(),
        author: who(v),
        is_bot: false,
        trusted: false,
        body: opt_str(v, "body"),
        url: opt_str(v, "html_url"),
        at: opt_str(v, at),
    }
}

/// Where a line comment sits: the line, and whether it is of the old version. `None` once the
/// diff no longer has it.
fn place(comment: &Value) -> (Option<u32>, bool) {
    match (
        small(comment, "position"),
        small(comment, "original_position"),
    ) {
        (0, 0) => (None, false),
        (0, old) => (Some(old), true),
        (new, _) => (Some(new), false),
    }
}

/// Forgejo has no threads, so the comments on one line are one.
fn threads(comments: &[Value]) -> Vec<PrThread> {
    let mut threads: Vec<PrThread> = Vec::new();
    for comment in comments {
        let path = opt_str(comment, "path");
        let (line, old_side) = place(comment);
        let resolved = comment["resolver"].is_object();
        let said = note(comment, "created_at");
        match threads
            .iter_mut()
            .find(|t| line.is_some() && t.path == path && t.line == line && t.old_side == old_side)
        {
            Some(thread) => {
                thread.resolved |= resolved;
                thread.notes.push(said);
            }
            None => threads.push(PrThread {
                id: said.id.clone(),
                outdated: line.is_none(),
                path,
                line,
                old_side,
                resolved,
                notes: vec![said],
            }),
        }
    }
    for thread in &mut threads {
        thread.notes.sort_by(|a, b| a.at.cmp(&b.at));
    }
    threads
}

fn issue_info(v: &Value) -> Result<IssueInfo> {
    let number = v["number"]
        .as_u64()
        .ok_or_else(|| Error::Parse("an issue without a number".to_owned()))?;
    let labelled = labels(v);
    Ok(IssueInfo {
        host: PrHost::Forgejo,
        number,
        title: opt_str(v, "title"),
        url: opt_str(v, "html_url"),
        body: opt_str(v, "body"),
        labels: labelled.iter().map(|(name, _)| name.clone()).collect(),
        closed: v["state"] == "closed",
        facts: IssueFacts {
            author: who(v),
            assignees: logins_of(v, "assignees"),
            comments: num(v, "comments"),
            created_at: opt_str(v, "created_at"),
            updated_at: opt_str(v, "updated_at"),
            label_colors: labelled.into_iter().map(|(_, color)| color).collect(),
        },
    })
}

impl Server<'_> {
    /// The issue itself. A pull request number is refused: Forgejo serves it here too.
    fn issue_value(&self, number: u64) -> Result<Value> {
        let v = self.get(&format!("{}/issues/{number}", self.repo))?;
        if v["pull_request"].is_object() {
            return Err(Error::InvalidInput(format!(
                "#{number} is a pull request, not an issue"
            )));
        }
        Ok(v)
    }

    fn react(&self, number: u64, subject: &str, content: Reaction, on: bool) -> Result<()> {
        let path = match subject.split_once(':') {
            Some(("issue", id)) if id == number.to_string() => {
                format!("{}/issues/{number}/reactions", self.repo)
            }
            Some(("comment", id)) if id.parse::<u64>().is_ok() => {
                format!("{}/issues/comments/{id}/reactions", self.repo)
            }
            _ => return Err(unsupported("unsupported reaction subject")),
        };
        let name = REACTIONS
            .iter()
            .find(|(reaction, _)| *reaction == content)
            .map_or("", |(_, name)| name);
        let method = if on { "POST" } else { "DELETE" };
        self.write(method, &path, Some(json!({ "content": name })))
    }

    fn comment(&self, number: u64, body: &str) -> Result<()> {
        filled(body, "comment")?;
        let path = format!("{}/issues/{number}/comments", self.repo);
        self.write("POST", &path, Some(json!({ "body": body })))
    }

    fn edit_title(&self, number: u64, title: &str) -> Result<Value> {
        let path = format!("{}/pulls/{number}", self.repo);
        let reply = self.send("PATCH", &path, Some(&json!({ "title": title })))?;
        self.value(&reply).or_else(|_| self.pull(number))
    }

    /// Forgejo has no draft flag to set: a title that starts with `WIP:` is the draft.
    fn set_draft(&self, number: u64, draft: bool) -> Result<()> {
        let mut pull = self.pull(number)?;
        if draft {
            if is_draft(&pull) {
                return Ok(());
            }
            let title = format!("WIP: {}", opt_str(&pull, "title"));
            if title.len() > 255 {
                return Err(unsupported("The title is too long for a `WIP:` prefix."));
            }
            if !is_draft(&self.edit_title(number, &title)?) {
                return Err(unsupported("This server does not take `WIP:` as a draft."));
            }
            return Ok(());
        }
        // `WIP: WIP: …` is possible; each pass takes one off.
        for _ in 0..3 {
            if !is_draft(&pull) {
                return Ok(());
            }
            let title = opt_str(&pull, "title");
            let rest = wip(&title).map(|length| title[length..].trim_start().to_owned());
            let Some(rest) = rest.filter(|rest| !rest.is_empty()) else {
                break;
            };
            pull = self.edit_title(number, &rest)?;
        }
        if is_draft(&pull) {
            return Err(unsupported(
                "This server marks it a draft by a title prefix Perihelion does not know. Edit \
                 the title.",
            ));
        }
        Ok(())
    }

    fn merge(&self, number: u64, method: MergeMethod, head: &str, when_green: bool) -> Result<()> {
        let pull = self.pull(number)?;
        if pull["merged"] == true {
            return Err(Error::InvalidInput(format!("#{number} is already merged")));
        }
        let delete = self.get(&self.repo)?["default_delete_branch_after_merge"] == true;
        let mut body = json!({
            "Do": method_word(method),
            "head_commit_id": head,
            "delete_branch_after_merge": delete,
        });
        if when_green {
            body["merge_when_checks_succeed"] = json!(true);
        }
        let path = format!("{}/pulls/{number}/merge", self.repo);
        match self.write("POST", &path, Some(body)) {
            // The merge comes before the delete, so a refused delete still merged.
            Err(error) if delete => match self.pull(number) {
                Ok(pull) if pull["merged"] == true => Ok(()),
                _ => Err(error),
            },
            done => done,
        }
    }
}

fn filled(text: &str, what: &str) -> Result<()> {
    if text.trim().is_empty() {
        Err(Error::InvalidInput(format!("empty {what}")))
    } else {
        Ok(())
    }
}

/// The `https` and `ssh` addresses in a repository Forgejo or Gitea made.
fn made(v: &Value) -> NewRepository {
    NewRepository {
        web_url: opt_str(v, "html_url"),
        https_url: opt_str(v, "clone_url"),
        ssh_url: opt_str(v, "ssh_url"),
    }
}

/// The sign-in a repository named without its server goes to: the only server signed in to,
/// `fj`'s first, else `gt`'s default.
fn only_login<'a>(logins: &'a [Login], fj: bool, default: &str) -> Result<&'a Login> {
    let server = |url: &str| url.trim_end_matches('/').to_ascii_lowercase();
    let by = |cli: Cli| -> Vec<&Login> { logins.iter().filter(|l| l.cli == cli).collect() };
    let mut found = if fj { by(Cli::Fj) } else { Vec::new() };
    if found.is_empty() {
        found = by(Cli::Gt);
        if found.iter().any(|l| server(&l.url) == server(default)) {
            found.retain(|l| server(&l.url) == server(default));
        }
    }
    let mut servers: Vec<String> = found.iter().map(|l| server(&l.url)).collect();
    servers.sort();
    servers.dedup();
    if servers.len() != 1 {
        return Err(unsupported(if servers.is_empty() {
            "Sign in with `fj --host <server> auth add-token` or `gt auth login`."
        } else {
            "Several servers are signed in. Name the server, such as \
             https://your-server/owner/repo, or choose one with `gt config set \
             default_host <server-url>`."
        }));
    }
    Ok(found[0])
}

/// The sign-ins, whether `fj`'s are usable, and `gt`'s default server.
fn creation_logins(dir: &Path) -> (Vec<Login>, bool, String) {
    let logins = logins();
    let fj = logins.iter().any(|login| login.cli == Cli::Fj) && installed("fj");
    let args = ["config", "get", "default_host"].map(str::to_owned);
    let default = run_cli(dir, "gt", &args)
        .ok()
        .flatten()
        .filter(|out| out.code == Some(0))
        .map(|out| out.stdout)
        .unwrap_or_default();
    (logins, fj, default)
}

/// The address of the server a new `owner/name` is created on.
pub(crate) fn publish_server() -> Result<String> {
    let (logins, fj, default) = creation_logins(&std::env::temp_dir());
    Ok(only_login(&logins, fj, &default)?.url.clone())
}

/// The repository `name` stands for: a full address names its server, `owner/name` goes to
/// [`only_login`]'s.
fn target(logins: &[Login], fj: bool, default: &str, name: &str) -> Result<RepoId> {
    let (domain, path) = if name.contains("://") {
        let (domain, path) = address(name);
        (domain.to_owned(), path.trim_end_matches(".git").to_owned())
    } else {
        let (domain, mount) = address(&only_login(logins, fj, default)?.url);
        let path = match mount {
            "" => name.to_owned(),
            mount => format!("{mount}/{name}"),
        };
        (domain.to_owned(), path)
    };
    Ok(RepoId {
        host: PrHost::Forgejo,
        domain,
        path,
    })
}

impl Forge for Forgejo {
    fn create_repository(&self, dir: &Path, name: &str, private: bool) -> Result<NewRepository> {
        let (logins, fj, default) = creation_logins(&std::env::temp_dir());
        let repo = target(&logins, fj, &default, name)?;
        let server = open(dir, &repo)?;
        let (owner, name) = server
            .repo
            .strip_prefix("repos/")
            .and_then(|path| path.split_once('/'))
            .ok_or_else(|| unsupported("That is not a repository."))?;
        let me = server.me()?;
        let path = match owner.eq_ignore_ascii_case(&encode(&me)) {
            true => "user/repos".to_owned(),
            false => format!("orgs/{owner}/repos"),
        };
        let body = json!({
            "name": crate::azure::decode(name),
            "private": private,
            "auto_init": false,
        });
        let reply = server.send("POST", &path, Some(&body))?;
        let value = server
            .value(&reply)
            .map_err(|error| Error::Unsure(error.to_string()))?;
        Ok(made(&value))
    }

    fn default_branch(&self, dir: &Path, repo: &RepoId) -> Result<String> {
        let server = open(dir, repo)?;
        some(&server.get(&server.repo)?, "default_branch")
            .ok_or_else(|| unsupported("The server names no default branch."))
    }

    fn branch_pr(
        &self,
        dir: &Path,
        repo: &RepoId,
        branch: &str,
    ) -> Result<Option<PullRequestInfo>> {
        let server = open(dir, repo)?;
        let path = format!("{}/pulls?state=all&sort=recentupdate", server.repo);
        let mut ended = None;
        for n in 1..=5 {
            let (rows, more) = server.page(&path, n)?;
            for row in &rows {
                if opt_str(&row["head"], "ref") != branch || !same_repository(row) {
                    continue;
                }
                // An open one wins over one that is over.
                if row["state"] == "open" {
                    return info(row).map(Some);
                }
                if ended.is_none() {
                    ended = Some(info(row)?);
                }
            }
            if !more {
                break;
            }
        }
        Ok(ended)
    }

    fn pr_info(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PullRequestInfo> {
        info(&open(dir, repo)?.pull(number)?)
    }

    fn rows(
        &self,
        dir: &Path,
        repo: &RepoId,
        state: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PrRow>> {
        let server = open(dir, repo)?;
        let asked = match state {
            "merged" => "closed",
            "open" | "closed" | "all" => state,
            _ => return Err(unsupported("unknown state")),
        };
        let path = format!("{}/pulls?state={asked}&sort=recentupdate", server.repo);
        // The list has no search, so the titles read are what is searched.
        let query = query.trim().to_lowercase();
        let mut rows = Vec::new();
        for n in 1..=PAGES {
            let (found, more) = server.page(&path, n)?;
            for row in &found {
                let skip = (state == "merged" && row["merged"] != true)
                    || (!query.is_empty()
                        && !opt_str(row, "title").to_lowercase().contains(&query));
                if skip {
                    continue;
                }
                rows.push(PrRow {
                    info: info(row)?,
                    author: who(row),
                    labels: labels(row),
                    review: None,
                    checks: None,
                    conflicting: false,
                    review_requests: logins_of(row, "requested_reviewers"),
                    created_at: opt_str(row, "created_at"),
                    updated_at: opt_str(row, "updated_at"),
                    additions: num(row, "additions"),
                    deletions: num(row, "deletions"),
                });
            }
            if !more || rows.len() >= limit {
                break;
            }
        }
        rows.truncate(limit);
        Ok(rows)
    }

    fn create(&self, dir: &Path, repo: &RepoId, new: &NewPull<'_>) -> Result<String> {
        let server = open(dir, repo)?;
        let base = match new.base {
            Some(base) => base.to_owned(),
            None => self.default_branch(dir, repo)?,
        };
        let head = if new.from.same(repo) {
            new.head.to_owned()
        } else {
            let owner = new.from.path.rsplit('/').nth(1).unwrap_or_default();
            format!("{owner}:{}", new.head)
        };
        let title = match new.draft && wip(new.title).is_none() {
            true => format!("WIP: {}", new.title),
            false => new.title.to_owned(),
        };
        if title.len() > 255 {
            return Err(unsupported("The title is longer than 255 characters."));
        }
        let body = json!({ "base": base, "head": head, "title": title, "body": new.body });
        let reply = server.send("POST", &format!("{}/pulls", server.repo), Some(&body))?;
        server
            .value(&reply)
            .ok()
            .and_then(|v| some(&v, "html_url"))
            .ok_or_else(|| {
                Error::Unsure("The server opened the pull request but named no address.".to_owned())
            })
    }

    fn detail(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PrDetail> {
        let server = open(dir, repo)?;
        let pull = server.pull(number)?;
        let settings = server.get(&server.repo)?;
        let viewer = server.me()?;
        let info = info(&pull)?;
        let open_now = info.state == "OPEN";
        let state = match info.state.as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ if info.is_draft => PrState::Draft,
            _ => PrState::Open,
        };
        let (reviews, _) = server.list(&format!("{}/pulls/{number}/reviews", server.repo))?;
        let reviewers = reviewers(&pull, &reviews, &info.head_sha);
        let (statuses, checks_truncated) = if info.head_sha.is_empty() {
            (Vec::new(), false)
        } else {
            server.list(&format!(
                "{}/statuses/{}?sort=recentupdate",
                server.repo,
                encode(&info.head_sha)
            ))?
        };
        let checks = checks(&statuses);
        let (raw, commits_truncated) = server.list(&format!(
            "{}/pulls/{number}/commits?files=false&verification=false",
            server.repo
        ))?;
        let mut commits: Vec<PrCommit> = raw
            .iter()
            .map(|c| PrCommit {
                oid: opt_str(c, "sha"),
                subject: opt_str(&c["commit"], "message")
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
                author: some(&c["author"], "login")
                    .unwrap_or_else(|| opt_str(&c["commit"]["author"], "name")),
                at: opt_str(&c["commit"]["committer"], "date"),
            })
            .collect();
        commits.sort_by(|a, b| a.at.cmp(&b.at));
        // Only the timeline says whether a merge waits for the checks.
        let auto_merge = open_now
            .then(|| server.list(&format!("{}/issues/{number}/timeline", server.repo)))
            .and_then(std::result::Result::ok)
            .is_some_and(|(events, _)| {
                events
                    .iter()
                    .rev()
                    .find_map(|event| match event["type"].as_str()? {
                        "pull_scheduled_merge" => Some(true),
                        "pull_cancel_scheduled_merge" => Some(false),
                        _ => None,
                    })
                    == Some(true)
            });
        let can_write = settings["permissions"]["push"] == true && settings["archived"] != true;
        let methods = merge_methods(&settings);
        let pending = checks_state(&checks) == Some(ChecksState::Pending);
        let base_sha = opt_str(&pull["base"], "sha");
        let merge_base = opt_str(&pull, "merge_base");
        Ok(PrDetail {
            state,
            repository: repo.clone(),
            is_private: settings["private"] == true,
            body: opt_str(&pull, "body"),
            author: who(&pull),
            viewer,
            created_at: opt_str(&pull, "created_at"),
            updated_at: opt_str(&pull, "updated_at"),
            merged_at: some(&pull, "merged_at"),
            closed_at: some(&pull, "closed_at"),
            is_fork: !same_repository(&pull),
            additions: small(&pull, "additions"),
            deletions: small(&pull, "deletions"),
            changed_files: small(&pull, "changed_files"),
            labels: labels(&pull)
                .into_iter()
                .map(|(name, color)| PrLabel {
                    name,
                    color: Some(color).filter(|color| !color.is_empty()),
                })
                .collect(),
            reviewers,
            // As T3 Code: the server says of no approval whether it counts.
            decision: None,
            // `false` also stands for drafts and checks of conflicts that have not finished.
            mergeable: match pull["mergeable"].as_bool() {
                Some(true) if open_now => Mergeability::Mergeable,
                _ => Mergeability::Unknown,
            },
            behind_base: open_now
                && !merge_base.is_empty()
                && !base_sha.is_empty()
                && merge_base != base_sha,
            checks,
            checks_truncated,
            commits,
            commits_truncated,
            auto_merge: auto_merge.then(|| methods.first().copied().unwrap_or(MergeMethod::Merge)),
            can_auto_merge: open_now && pending,
            merge_methods: methods,
            can_write,
            workflows_waiting: 0,
            info,
        })
    }

    fn activity(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<PrActivity> {
        let server = open(dir, repo)?;
        let pull = server.pull(number)?;
        let (comments, cut) = server.list(&format!("{}/issues/{number}/comments", server.repo))?;
        let (reviews, more) = server.list(&format!("{}/pulls/{number}/reviews", server.repo))?;
        let mut truncated = cut || more;
        let mut lines = Vec::new();
        let commented: Vec<&Value> = reviews
            .iter()
            .filter(|review| num(review, "comments_count") > 0)
            .collect();
        truncated |= commented.len() > EACH;
        for review in commented.into_iter().rev().take(EACH) {
            lines.extend(
                server
                    .list(&format!(
                        "{}/pulls/{number}/reviews/{}/comments",
                        server.repo,
                        num(review, "id")
                    ))?
                    .0,
            );
        }
        lines.sort_by_key(|comment| num(comment, "id"));
        let head = opt_str(&pull["head"], "sha");
        Ok(PrActivity {
            threads: threads(&lines),
            comments: comments.iter().map(|c| note(c, "created_at")).collect(),
            reviews: reviews
                .iter()
                .filter_map(|review| {
                    let outcome = if review["dismissed"] == true {
                        Some(ReviewOutcome::Dismissed)
                    } else {
                        outcome(&opt_str(review, "state"))
                    }?;
                    Some(PrReview {
                        note: note(review, "submitted_at"),
                        outcome: Some(outcome),
                        commit: some(review, "commit_id").or_else(|| Some(head.clone())),
                    })
                })
                .collect(),
            truncated,
        })
    }

    fn diff(&self, dir: &Path, repo: &RepoId, number: u64, commit: Option<&str>) -> Result<PrDiff> {
        let server = open(dir, repo)?;
        let head = |server: &Server<'_>| -> Result<String> {
            Ok(opt_str(&server.pull(number)?["head"], "sha"))
        };
        let (path, before) = match commit {
            Some(sha) => (
                format!("{}/git/commits/{sha}.diff", server.repo),
                sha.to_owned(),
            ),
            None => (
                format!("{}/pulls/{number}.diff", server.repo),
                head(&server)?,
            ),
        };
        let patch = server.send("GET", &path, None)?.body;
        if commit.is_none() && head(&server)? != before {
            return Err(unsupported(
                "New commits were pushed while the diff was read.",
            ));
        }
        Ok(PrDiff {
            patch,
            head: before,
            partial: false,
            omitted: Vec::new(),
        })
    }

    fn viewer(&self, dir: &Path, repo: &RepoId) -> Result<String> {
        open(dir, repo)?.me()
    }

    fn change(&self, dir: &Path, repo: &RepoId, number: u64, action: &PrAction) -> Result<()> {
        let server = open(dir, repo)?;
        let pull_path = format!("{}/pulls/{number}", server.repo);
        match action {
            PrAction::Merge { method, head } => server.merge(number, *method, head, false),
            PrAction::EnableAutoMerge { method, head } => server.merge(number, *method, head, true),
            PrAction::DisableAutoMerge => {
                server.write("DELETE", &format!("{pull_path}/merge"), None)
            }
            PrAction::Ready => server.set_draft(number, false),
            PrAction::Draft => server.set_draft(number, true),
            PrAction::Close => {
                server.write("PATCH", &pull_path, Some(json!({ "state": "closed" })))
            }
            PrAction::Reopen => server.write("PATCH", &pull_path, Some(json!({ "state": "open" }))),
            PrAction::Approve { head } => {
                if opt_str(&server.pull(number)?["head"], "sha") != *head {
                    return Err(Error::InvalidInput(format!(
                        "#{number} has new commits; refresh it before approving"
                    )));
                }
                let body = json!({ "event": "APPROVED", "body": "", "commit_id": head });
                server.write("POST", &format!("{pull_path}/reviews"), Some(body))
            }
            PrAction::Comment(body) => server.comment(number, body),
            PrAction::SetTitle(title) => {
                filled(title, "title")?;
                server.write("PATCH", &pull_path, Some(json!({ "title": title })))
            }
            PrAction::SetBody(body) => {
                server.write("PATCH", &pull_path, Some(json!({ "body": body })))
            }
            PrAction::AddLabel(name) => {
                let ids = server.label_ids(std::slice::from_ref(name))?;
                let path = format!("{}/issues/{number}/labels", server.repo);
                server.write("POST", &path, Some(json!({ "labels": ids })))
            }
            PrAction::RemoveLabel(name) => {
                let ids = server.label_ids(std::slice::from_ref(name))?;
                let id = ids.first().copied().unwrap_or_default();
                let path = format!("{}/issues/{number}/labels/{id}", server.repo);
                server.write("DELETE", &path, None)
            }
            PrAction::AskReview(login) | PrAction::UnaskReview(login) => {
                filled(login, "reviewer")?;
                let method = match action {
                    PrAction::AskReview(_) => "POST",
                    _ => "DELETE",
                };
                let path = format!("{pull_path}/requested_reviewers");
                server.write(method, &path, Some(json!({ "reviewers": [login] })))
            }
            PrAction::React {
                subject,
                content,
                on,
            } => server.react(number, subject, *content, *on),
            PrAction::EditComment { id, body, .. } => {
                filled(body, "comment")?;
                let id: u64 = id
                    .parse()
                    .map_err(|_| unsupported("that is not a comment"))?;
                let path = format!("{}/issues/comments/{id}", server.repo);
                server.write("PATCH", &path, Some(json!({ "body": body })))
            }
            PrAction::Revert => Err(unsupported("Forgejo cannot revert a pull request.")),
            PrAction::ResolveThread { .. } => Err(unsupported(
                "Forgejo resolves conversations only on its own pages.",
            )),
            PrAction::DeleteBranch(_) => Err(unsupported(
                "Perihelion deletes no branch on Forgejo; use the server's page.",
            )),
            PrAction::ApproveWorkflows { .. } => Err(unsupported(
                "Only GitHub holds workflows back for approval.",
            )),
        }
    }

    fn review(
        &self,
        dir: &Path,
        repo: &RepoId,
        number: u64,
        review: &ReviewSubmission,
        result: &mut ReviewResult,
        _posted: &mut dyn FnMut(Posted),
    ) -> Result<()> {
        if review.verdict == Verdict::RequestChanges && review.body.trim().is_empty() {
            return Err(unsupported(
                "Forgejo wants a summary with a request for changes.",
            ));
        }
        let server = open(dir, repo)?;
        let comments: Vec<Value> = review
            .comments
            .iter()
            .map(|comment| {
                let path = match (&comment.old_path, comment.old_side) {
                    (Some(old), true) => old,
                    _ => &comment.path,
                };
                let (old, new) = match comment.old_side {
                    true => (comment.line, 0),
                    false => (0, comment.line),
                };
                json!({
                    "path": path,
                    "body": comment.body,
                    "old_position": old,
                    "new_position": new,
                })
            })
            .collect();
        let event = match review.verdict {
            Verdict::Approve => "APPROVED",
            Verdict::RequestChanges => "REQUEST_CHANGES",
            Verdict::Comment => "COMMENT",
        };
        let body = json!({
            "event": event,
            "body": review.body,
            "commit_id": review.head,
            "comments": comments,
        });
        server.write(
            "POST",
            &format!("{}/pulls/{number}/reviews", server.repo),
            Some(body),
        )?;
        // One request holds the whole review.
        result.posted = review.comments.iter().map(|c| c.id).collect();
        result.body_posted = true;
        Ok(())
    }

    fn collaborators(&self, dir: &Path, repo: &RepoId) -> Result<(Vec<String>, bool)> {
        let server = open(dir, repo)?;
        // Not paged by the server: every page holds them all.
        let users = server.get(&format!("{}/assignees", server.repo))?;
        let logins = users
            .as_array()
            .into_iter()
            .flatten()
            .map(|user| opt_str(user, "login"))
            .filter(|login| !login.is_empty())
            .collect();
        Ok((logins, false))
    }

    fn labels(&self, dir: &Path, repo: &RepoId) -> Result<(Vec<PrLabel>, bool)> {
        let (labels, more) = open(dir, repo)?.all_labels()?;
        let labels = labels
            .iter()
            .map(|label| PrLabel {
                name: opt_str(label, "name"),
                color: some(label, "color").map(|color| color.trim_start_matches('#').to_owned()),
            })
            .filter(|label| !label.name.is_empty())
            .collect();
        Ok((labels, more))
    }

    fn reactions(
        &self,
        dir: &Path,
        repo: &RepoId,
        number: u64,
        _pull: bool,
    ) -> Result<IssueReactions> {
        let server = open(dir, repo)?;
        let me = server.me()?;
        let (own, _) = server.list(&format!("{}/issues/{number}/reactions", server.repo))?;
        let (comments, _) = server.list(&format!("{}/issues/{number}/comments", server.repo))?;
        let mut all = BTreeMap::new();
        for (ix, comment) in comments.iter().rev().enumerate() {
            let id = num(comment, "id");
            let rows = if ix < EACH {
                let path = format!("{}/issues/comments/{id}/reactions", server.repo);
                server.get(&path)?.as_array().cloned().unwrap_or_default()
            } else {
                Vec::new()
            };
            let mine = who(comment) == me;
            all.insert(
                id.to_string(),
                reactable(format!("comment:{id}"), &rows, &me, mine),
            );
        }
        Ok(IssueReactions {
            issue: reactable(format!("issue:{number}"), &own, &me, false),
            comments: all,
        })
    }

    fn issues(
        &self,
        dir: &Path,
        repo: &RepoId,
        state: IssueState,
        query: &str,
        filter: &IssueFilter,
        limit: usize,
    ) -> Result<Vec<IssueInfo>> {
        let server = open(dir, repo)?;
        let state = match state {
            IssueState::Open => "open",
            IssueState::Closed => "closed",
            IssueState::All => "all",
        };
        let mut path = format!("{}/issues?type=issues&state={state}", server.repo);
        if !query.is_empty() {
            path.push_str(&format!("&q={}", encode(query)));
        }
        if !filter.labels.is_empty() {
            path.push_str(&format!("&labels={}", encode(&filter.labels.join(","))));
        }
        let me = |server: &Server<'_>| server.me().map(|me| encode(&me));
        match &filter.assignee {
            Some(Assignee::Me) => path.push_str(&format!("&assigned_by={}", me(&server)?)),
            Some(Assignee::Named(name)) => {
                path.push_str(&format!("&assigned_by={}", encode(name)));
            }
            None => {}
        }
        match filter.mine {
            Some(Mine::Authored) => path.push_str(&format!("&created_by={}", me(&server)?)),
            Some(Mine::Mentioned) => path.push_str(&format!("&mentioned_by={}", me(&server)?)),
            None => {}
        }
        let mut issues = Vec::new();
        for n in 1..=PAGES {
            let (rows, more) = server.page(&path, n)?;
            for row in &rows {
                issues.push(issue_info(row)?);
            }
            if !more || issues.len() >= limit {
                break;
            }
        }
        // The server takes no order, so what was read is put in order.
        issues.sort_by(|a, b| match filter.newest {
            true => b.facts.created_at.cmp(&a.facts.created_at),
            false => b.facts.updated_at.cmp(&a.facts.updated_at),
        });
        issues.truncate(limit);
        Ok(issues)
    }

    fn issue(&self, dir: &Path, repo: &RepoId, number: u64) -> Result<IssueDetail> {
        let server = open(dir, repo)?;
        let v = server.issue_value(number)?;
        let (comments, _) = server.list(&format!("{}/issues/{number}/comments", server.repo))?;
        let info = issue_info(&v)?;
        Ok(IssueDetail {
            closed: info.closed,
            author: who(&v),
            comments: comments
                .iter()
                .map(|c| IssueComment {
                    id: num(c, "id").to_string(),
                    author: who(c),
                    body: opt_str(c, "body"),
                    at: opt_str(c, "created_at"),
                })
                .collect(),
            info,
        })
    }

    fn change_issue(
        &self,
        dir: &Path,
        repo: &RepoId,
        number: u64,
        action: &IssueAction,
    ) -> Result<()> {
        let server = open(dir, repo)?;
        // Refuses a pull request number before anything is changed.
        server.issue_value(number)?;
        let path = format!("{}/issues/{number}", server.repo);
        match action {
            IssueAction::Comment(body) => server.comment(number, body),
            IssueAction::Edit { title, body } => {
                filled(title, "title")?;
                server.write(
                    "PATCH",
                    &path,
                    Some(json!({ "title": title, "body": body })),
                )
            }
            IssueAction::Close => server.write("PATCH", &path, Some(json!({ "state": "closed" }))),
            IssueAction::Reopen => server.write("PATCH", &path, Some(json!({ "state": "open" }))),
            IssueAction::React {
                subject,
                content,
                on,
            } => server.react(number, subject, *content, *on),
        }
    }

    fn create_issue(&self, dir: &Path, repo: &RepoId, issue: &NewIssue) -> Result<IssueInfo> {
        let server = open(dir, repo)?;
        let body = json!({
            "title": issue.title,
            "body": issue.body,
            "labels": server.label_ids(&issue.labels)?,
            "assignees": issue.assignees,
        });
        let unsure = |error: Error| {
            Error::Unsure(format!(
                "{error} Perihelion couldn't tell whether the issue was filed, so check {} \
                 before filing it again.",
                repo.path
            ))
        };
        let reply = server
            .send("POST", &format!("{}/issues", server.repo), Some(&body))
            .map_err(|error| match error.unsure() {
                true => unsure(error),
                false => error,
            })?;
        server
            .value(&reply)
            .and_then(|v| issue_info(&v))
            .map_err(unsure)
    }

    fn issue_choices(&self, dir: &Path, repo: &RepoId) -> Result<IssueChoices> {
        let (labels, _) = self.labels(dir, repo)?;
        let (people, _) = self.collaborators(dir, repo)?;
        Ok(IssueChoices {
            labels: labels.into_iter().map(|label| label.name).collect(),
            people: people
                .into_iter()
                .map(|login| Person {
                    id: login.clone(),
                    name: login,
                })
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests;
