//! One request to a tracker through the system `curl`. The address, the key and the
//! body travel on its stdin, so none of them is in a process list, and no redirect
//! is followed.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use crate::text_generation::{brief, quoted, run};

const TIMEOUT: Duration = Duration::from_secs(30);
/// The most one answer may weigh.
const ANSWER_BYTES: u64 = 4 * 1024 * 1024;

/// How a request proves who asks.
pub(super) enum Auth<'a> {
    /// The key as the `Authorization` header, as Linear takes a personal API key.
    Key(&'a str),
    /// Basic authentication, as Jira Cloud takes an email and API token.
    Basic { user: &'a str, token: &'a str },
}

impl Auth<'_> {
    fn secret(&self) -> &str {
        match self {
            Self::Key(key) => key,
            Self::Basic { token, .. } => token,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The local fake server a test's requests go to instead of the tracker.
    pub(crate) static FAKE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Why a request failed, as a sentence for the user that never holds the key.
pub(super) struct Refused {
    /// The HTTP status, 0 when there was no answer.
    pub status: u16,
    pub message: String,
}

impl From<String> for Refused {
    fn from(message: String) -> Self {
        Self { status: 0, message }
    }
}

/// Sends `body` (or nothing) to `url` and returns the JSON answer, `Null` for an
/// empty one. Errors are sentences for the user and never hold the key.
pub(super) fn send(
    service: &str,
    method: &str,
    url: &str,
    auth: &Auth<'_>,
    body: Option<&Value>,
) -> Result<Value, String> {
    request(service, method, url, auth, body).map_err(|refused| refused.message)
}

/// [`send`], keeping the status of a refusal.
pub(super) fn request(
    service: &str,
    method: &str,
    url: &str,
    auth: &Auth<'_>,
    body: Option<&Value>,
) -> Result<Value, Refused> {
    let secret = auth.secret();
    if secret.chars().any(char::is_control) {
        return Err("The key has characters that can't be sent."
            .to_owned()
            .into());
    }
    #[cfg(test)]
    let fake = FAKE.with_borrow(Clone::clone);
    #[cfg(not(test))]
    let fake: Option<String> = None;
    let (url, protocol) = match &fake {
        // The path after the host is kept.
        Some(base) => {
            let path = url.splitn(4, '/').nth(3).unwrap_or_default();
            (format!("{base}/{path}"), "=http")
        }
        None => (url.to_owned(), "=https"),
    };
    let mut config = format!("url = {}\n", quoted(&url));
    let mut line = |name: &str, value: &str| {
        config.push_str(&format!("{name} = {}\n", quoted(value)));
    };
    line("request", method);
    line("header", "Accept: application/json");
    match auth {
        Auth::Key(key) => line("header", &format!("Authorization: {key}")),
        Auth::Basic { user, token } => line("user", &format!("{user}:{token}")),
    }
    if let Some(body) = body {
        line("header", "Content-Type: application/json");
        // Serialized JSON has no raw line break, so it stays one config line.
        line("data-raw", &body.to_string());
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
    command.args(["--write-out", "\n%{http_code}"]);
    let out = run(
        service,
        &mut command,
        Some(config.into_bytes()),
        TIMEOUT + Duration::from_secs(2),
        ANSWER_BYTES,
    )?;
    if !out.status.success() {
        return Err(format!("Couldn't reach {service}. Check your connection.").into());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, status) = text.rsplit_once('\n').unwrap_or(("", &text));
    let status: u16 = status.trim().parse().unwrap_or(0);
    let reply: Option<Value> = serde_json::from_str(body).ok();
    if (200..300).contains(&status) {
        if body.trim().is_empty() {
            return Ok(Value::Null);
        }
        let reply =
            reply.ok_or_else(|| format!("{service} returned a reply Perihelion couldn't read."))?;
        // GraphQL refuses with a 200 and a list of errors.
        return match said(&reply, secret).filter(|_| reply.get("errors").is_some()) {
            Some(said) => Err(Refused {
                status,
                message: format!("{service}: {said}"),
            }),
            None => Ok(reply),
        };
    }
    let reason = match status {
        301 | 302 | 303 | 307 | 308 => "answered with a redirect, which Perihelion does not follow",
        401 => "rejected the key",
        403 => "does not allow this",
        404 => "has nothing at that address",
        429 => "is rate-limiting requests",
        _ => "refused the request",
    };
    let message = match reply.and_then(|reply| said(&reply, secret)) {
        Some(said) if status != 401 => format!("{service} {reason}: {said}"),
        _ => format!("{service} {reason} (HTTP {status})."),
    };
    Err(Refused { status, message })
}

/// The first reason a refusal names: Linear's GraphQL errors, or Jira's messages.
fn said(reply: &Value, secret: &str) -> Option<String> {
    let text = reply["errors"][0]["message"]
        .as_str()
        .or_else(|| reply["errorMessages"][0].as_str())
        .or_else(|| {
            reply["errors"]
                .as_object()
                .and_then(|errors| errors.values().find_map(Value::as_str))
        })
        .or_else(|| reply["message"].as_str())?;
    // Some services quote the key back. Hidden before the cut, which could
    // otherwise leave a part of it.
    let text = match secret {
        "" => text.to_owned(),
        secret => text.replace(secret, "***"),
    };
    Some(brief(&text)).filter(|text| !text.is_empty())
}
