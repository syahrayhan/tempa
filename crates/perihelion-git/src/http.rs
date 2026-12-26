//! One request to a source host through the system `curl`. The address, the token and the
//! body travel on its stdin, so none of them is in a process list, and no redirect is
//! followed, so a token reaches no other host.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::git::run_with_input;
use crate::{Error, Result};

const TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 10 } else { 30 });
/// The most one answer may weigh.
pub(crate) const ANSWER_BYTES: u64 = 16 * 1024 * 1024;

/// How a request proves who asks.
#[derive(Clone, Copy)]
pub(crate) enum Auth<'a> {
    /// `Authorization: token …`, as Forgejo and Gitea take it.
    Token(&'a str),
    /// `Authorization: Bearer …`.
    Bearer(&'a str),
    /// A name and a secret; curl encodes them.
    Basic(&'a str, &'a str),
}

impl Auth<'_> {
    pub(crate) fn secret(&self) -> &str {
        match self {
            Self::Token(token) | Self::Bearer(token) | Self::Basic(_, token) => token,
        }
    }
}

/// What the host answered.
pub(crate) struct Reply {
    pub status: u16,
    pub body: String,
    /// The `Link` header, which says whether a list goes on.
    pub link: String,
    /// Where a redirect points; only the same server is ever asked there.
    pub location: String,
    /// Bitbucket Data Center's `X-AUSERNAME`: who the token belongs to.
    pub user: String,
    /// TanStack Source's `X-Log-Steps`: how long the parts of a job's log are.
    pub log_steps: String,
}

/// Why there is no answer.
pub(crate) struct NoReply {
    pub message: String,
    /// The request may have reached the host.
    pub sent: bool,
}

/// `value` as a quoted value of a curl config line.
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The answer to a plain `GET` of the `https` address `url`, without a sign-in:
/// `2xx` only, no redirect, at most `most` bytes within `timeout`.
pub fn fetch_public(
    url: &str,
    most: u64,
    timeout: Duration,
) -> std::result::Result<String, String> {
    let https = url
        .get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"));
    if !https || url.chars().any(char::is_control) {
        return Err("it is not an https address".to_owned());
    }
    let curl = if Path::new("/usr/bin/curl").is_file() {
        "/usr/bin/curl"
    } else {
        "curl"
    };
    let mut command = Command::new(curl);
    command.args(["-q", "--silent", "--globoff", "--config", "-"]);
    command.args(["--proto", "=https"]);
    command.args(["--max-time", &timeout.as_secs().max(1).to_string()]);
    command.args(["--max-filesize", &most.to_string()]);
    command.args(["--write-out", "\n%{http_code}"]);
    let out = run_with_input(
        &mut command,
        Some(format!("url = {}\n", quoted(url)).into_bytes()),
        timeout + Duration::from_secs(1),
        most + 8,
    )
    .map_err(|error| error.to_string())?;
    let text = String::from_utf8(out.stdout).map_err(|_| "the answer is not text".to_owned())?;
    let (body, status) = text.rsplit_once('\n').unwrap_or_default();
    if body.len() as u64 > most || out.status.code() == Some(63) {
        return Err("the answer is too large".to_owned());
    }
    if !out.status.success() || !status.starts_with('2') {
        return Err(match status {
            "" | "000" => "the server did not answer".to_owned(),
            status => format!("the server answered {status}"),
        });
    }
    Ok(body.to_owned())
}

/// Sends `body` (or nothing) to `url`. `http` is used only for an address that says so.
pub(crate) fn request(
    method: &str,
    url: &str,
    auth: Auth<'_>,
    accept: &str,
    body: Option<&str>,
) -> Result<std::result::Result<Reply, NoReply>> {
    let protocol = if url.starts_with("https://") {
        "=https"
    } else if url.starts_with("http://") {
        "=http"
    } else {
        return Err(Error::InvalidInput("not a web address".to_owned()));
    };
    let secret = auth.secret();
    let user = match auth {
        Auth::Basic(user, _) => user,
        _ => "",
    };
    // A line break would end its config line.
    if [url, secret, user, method, accept]
        .into_iter()
        .chain(body)
        .any(|value| value.chars().any(char::is_control))
    {
        return Err(Error::InvalidInput(
            "the request has characters that can't be sent".to_owned(),
        ));
    }
    let mut config = format!("url = {}\n", quoted(url));
    let mut line = |name: &str, value: &str| {
        config.push_str(&format!("{name} = {}\n", quoted(value)));
    };
    line("request", method);
    line("header", &format!("Accept: {accept}"));
    match auth {
        Auth::Token(token) => line("header", &format!("Authorization: token {token}")),
        Auth::Bearer(token) => line("header", &format!("Authorization: Bearer {token}")),
        Auth::Basic(user, secret) => line("user", &format!("{user}:{secret}")),
    }
    if let Some(body) = body {
        line("header", "Content-Type: application/json");
        line("data-raw", body);
    }
    let curl = if Path::new("/usr/bin/curl").is_file() {
        "/usr/bin/curl"
    } else {
        "curl"
    };
    let mut command = Command::new(curl);
    // `-q` first: no user curlrc. Redirects are not followed without `--location`.
    command.args(["-q", "--silent", "--globoff", "--config", "-"]);
    command.args(["--proto", protocol]);
    command.args(["--noproxy", "localhost,127.0.0.1,::1"]);
    command.args(["--max-time", &TIMEOUT.as_secs().to_string()]);
    command.args(["--max-filesize", &ANSWER_BYTES.to_string()]);
    command.args([
        "--write-out",
        "\n%{http_code}\n%header{location}\n%header{link}\n%header{x-ausername}\n%header{x-log-steps}",
    ]);
    let out = run_with_input(
        &mut command,
        Some(config.into_bytes()),
        TIMEOUT + Duration::from_secs(2),
        ANSWER_BYTES,
    );
    let out = match out {
        Ok(out) => out,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Err(NoReply {
                message: "`curl` isn't installed.".to_owned(),
                sent: false,
            }));
        }
        Err(error) => {
            return Ok(Err(NoReply {
                message: error.to_string(),
                sent: true,
            }));
        }
    };
    let code = out.status.code();
    if !out.status.success() {
        // 6 and 7: the name or the connection failed, so nothing was sent.
        return Ok(Err(NoReply {
            message: format!(
                "The server couldn't be reached (curl exit {}).",
                code.map_or_else(|| "signal".to_owned(), |code| code.to_string())
            ),
            sent: !matches!(code, Some(6 | 7)),
        }));
    }
    if out.stdout.len() as u64 > ANSWER_BYTES {
        return Ok(Err(NoReply {
            message: "The server's answer was too large.".to_owned(),
            sent: true,
        }));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    // Header values hold no line break, so the last five lines are what `--write-out` added.
    let mut parts = text.rsplitn(6, '\n');
    let mut next = || parts.next().unwrap_or_default().to_owned();
    let log_steps = next();
    let (user, link, location, status) = (next(), next(), next(), next());
    Ok(Ok(Reply {
        status: status.parse().unwrap_or(0),
        body: next(),
        link,
        location,
        user,
        log_steps,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_is_https_in_any_case() {
        let why = |url| fetch_public(url, 10, Duration::from_secs(1)).unwrap_err();
        assert_eq!(why("http://127.0.0.1:9/x"), "it is not an https address");
        assert_eq!(why("HTTPS://127.0.0.1:9/x"), "the server did not answer");
    }
}
