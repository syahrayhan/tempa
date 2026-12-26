//! Calls to a REST host with a token saved in Settings. A redirect is followed only when it
//! stays on the server the call was made to, so the token reaches no other one, and nothing
//! that writes is sent twice.

use serde_json::Value;

use crate::http::{self, Auth, Reply};
use crate::pr::opt_str;
use crate::{Error, Result};

const JSON: &str = "application/json";
/// How often one read may be sent on by the server it asked.
const HOPS: usize = 3;
/// shortcut: 2000 entries of one list; raise it if a busier pull request turns up.
pub(crate) const PAGES: usize = 20;

/// The token a server takes, as the one process that sends it holds it.
pub(crate) enum Secret {
    Bearer(String),
    Basic(String, String),
}

impl Secret {
    fn auth(&self) -> Auth<'_> {
        match self {
            Self::Bearer(token) => Auth::Bearer(token),
            Self::Basic(user, token) => Auth::Basic(user, token),
        }
    }
}

/// One server, with what proves who asks.
pub(crate) struct Api {
    /// The address every path is below, without a final `/`.
    pub base: String,
    pub secret: Secret,
}

/// `https://host:port` of `url`.
fn origin(url: &str) -> &str {
    let start = url.find("://").map_or(0, |at| at + 3);
    let end = url[start..].find('/').map_or(url.len(), |at| start + at);
    &url[..end]
}

impl Api {
    /// The full address of `path`, which is below the base or already on the base's server.
    fn url(&self, path: &str) -> Result<String> {
        if path.starts_with('/') && !path.starts_with("//") {
            Ok(format!("{}{path}", self.base))
        } else if path.contains("://") && origin(path) == origin(&self.base) {
            Ok(path.to_owned())
        } else {
            Err(Error::InvalidInput(format!(
                "{} pointed at another server, which is not asked.",
                self.base
            )))
        }
    }

    /// One request. The answer may be a refusal; only a lost one is an error here.
    pub(crate) fn call(
        &self,
        method: &str,
        path: &str,
        accept: &str,
        body: Option<&Value>,
    ) -> Result<Reply> {
        let mut url = self.url(path)?;
        let body = body.map(Value::to_string);
        let write = method != "GET";
        let lost = |why: String| {
            if write {
                Error::Unsure(format!(
                    "{why} Perihelion couldn't tell whether the change was made, so look at {} \
                     before you try again.",
                    origin(&self.base)
                ))
            } else {
                Error::InvalidInput(why)
            }
        };
        for _ in 0..=HOPS {
            let reply =
                match http::request(method, &url, self.secret.auth(), accept, body.as_deref())? {
                    Ok(reply) => reply,
                    Err(none) if none.sent => return Err(lost(none.message)),
                    Err(none) => return Err(Error::InvalidInput(none.message)),
                };
            if reply.status == 0 || reply.status >= 500 {
                return Err(lost(format!(
                    "The server gave no usable answer (HTTP {}).",
                    reply.status
                )));
            }
            if !write && matches!(reply.status, 301 | 302 | 303 | 307) {
                // A path in `Location` starts at the server, not below the API's own path.
                let location = &reply.location;
                url = match location.starts_with('/') && !location.starts_with("//") {
                    true => format!("{}{location}", origin(&self.base)),
                    false => self.url(location)?,
                };
                continue;
            }
            return Ok(reply);
        }
        Err(Error::InvalidInput(format!(
            "{} keeps redirecting.",
            origin(&self.base)
        )))
    }

    /// Why the host turned a request down, without the token should it quote it.
    pub(crate) fn refusal(&self, reply: &Reply) -> Error {
        let body: Value = serde_json::from_str(&reply.body).unwrap_or_default();
        // Cloud, Data Center, and whatever else says `message`.
        let said = [
            &body["error"]["message"],
            &body["errors"][0]["message"],
            &body["message"],
            // Problem details, as GitCafe writes them.
            &body["detail"],
            &body["title"],
        ]
        .into_iter()
        .find_map(Value::as_str)
        .unwrap_or_default();
        let secret = self.secret.auth().secret().to_owned();
        let said = match secret.as_str() {
            "" => said.to_owned(),
            secret => said.replace(secret, "***"),
        };
        let said: String = said.chars().take(300).collect();
        let why = match reply.status {
            301 | 302 | 303 | 307 | 308 => {
                "answered with a redirect, which Perihelion does not follow"
            }
            401 => "did not accept the sign-in",
            403 => "does not allow this",
            404 => "has nothing at that address",
            409 => "says it changed in the meantime or does not allow this now",
            429 => "is rate limiting",
            _ => "refused the request",
        };
        let detail = match said.as_str() {
            "" => String::new(),
            said => format!(": {said}"),
        };
        Error::InvalidInput(format!(
            "{} {why} (HTTP {}){detail}",
            origin(&self.base),
            reply.status
        ))
    }

    pub(crate) fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Reply> {
        let reply = self.call(method, path, JSON, body)?;
        match reply.status {
            200..300 => Ok(reply),
            _ => Err(self.refusal(&reply)),
        }
    }

    pub(crate) fn value(&self, reply: &Reply) -> Result<Value> {
        serde_json::from_str(&reply.body).map_err(|_| {
            Error::Parse(format!(
                "{} sent an answer that isn't JSON",
                origin(&self.base)
            ))
        })
    }

    pub(crate) fn get(&self, path: &str) -> Result<Value> {
        let reply = self.send("GET", path, None)?;
        self.value(&reply)
    }

    /// [`get`](Self::get), `None` when there is nothing there.
    pub(crate) fn find(&self, path: &str) -> Result<Option<Value>> {
        let reply = self.call("GET", path, JSON, None)?;
        match reply.status {
            404 => Ok(None),
            200..300 => self.value(&reply).map(Some),
            _ => Err(self.refusal(&reply)),
        }
    }

    /// A plain-text answer, such as a patch.
    pub(crate) fn text(&self, path: &str) -> Result<String> {
        let reply = self.call("GET", path, "text/plain", None)?;
        match reply.status {
            200..300 => Ok(reply.body),
            _ => Err(self.refusal(&reply)),
        }
    }

    /// Writes and reads nothing from the answer.
    pub(crate) fn write(&self, method: &str, path: &str, body: Option<Value>) -> Result<()> {
        self.send(method, path, body.as_ref()).map(drop)
    }
}

/// The message of a field, or `ghost` for a deleted account.
pub(crate) fn name_or_ghost(v: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|key| opt_str(v, key))
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "ghost".to_owned())
}

/// Refuses an empty `text`.
pub(crate) fn filled(text: &str, what: &str) -> Result<()> {
    if text.trim().is_empty() {
        Err(Error::InvalidInput(format!("empty {what}")))
    } else {
        Ok(())
    }
}
