//! Signing the user's URL servers in with OAuth, as T3 Code's
//! `McpClientOAuth` does (MIT): the sign-in is found from the server's answer,
//! a client is registered (or the user's own "OAuth client" used), PKCE, and
//! the answer comes back to a loopback port.
//!
//! Tokens live in the secret store and are only ever sent to the server they
//! were issued for, by the [gateway](crate::mcp_gateway). They travel on
//! `curl`'s stdin, and no redirect is followed.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream, ToSocketAddrs as _};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::engine::Engine;
use crate::settings::McpServerConfig;
use crate::text_generation::{quoted, run};

/// Metadata and token answers are small; a longer one is not read.
const ANSWER_BYTES: u64 = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);
/// How long a sign-in waits for the browser.
const SIGN_IN_LIMIT: Duration = Duration::from_secs(10 * 60);
/// A token this close to running out is renewed first.
const REFRESH_MARGIN: u64 = 5 * 60;

/// What went into a sign-in and what came out of it.
#[derive(Clone, Serialize, Deserialize)]
struct Grant {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    expires_at: Option<u64>,
    token_endpoint: String,
    client_id: String,
    /// Only a secret issued at registration; the user's own stays where it is.
    #[serde(default)]
    issued_secret: Option<String>,
    #[serde(default)]
    configured_client: bool,
    issuer: String,
    #[serde(default)]
    basic_auth: bool,
    /// The server's address when it was signed in.
    url: String,
}

/// The client the user registered with the server, filled in.
#[derive(Default)]
struct Configured {
    id: String,
    secret: Option<String>,
    issuer: String,
    token_endpoint: String,
}

struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: Option<String>,
    scopes: Vec<String>,
    basic_auth: bool,
}

/// A sign-in waiting for the browser.
pub struct McpSignIn {
    /// The page to open, only after the user asked for it.
    pub url: String,
    server: McpServerConfig,
    listener: TcpListener,
    redirect: String,
    state: String,
    verifier: String,
    client_id: String,
    issued_secret: Option<String>,
    configured_client: bool,
    discovery: Discovery,
    cancelled: Arc<AtomicBool>,
}

/// Sign-ins in progress and the locks of token renewals, by server.
#[derive(Default)]
pub(crate) struct SignIns {
    waiting: Mutex<std::collections::HashMap<String, Arc<AtomicBool>>>,
    renewing: Mutex<std::collections::HashMap<String, Arc<Mutex<()>>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Where a token or a secret may go: `https`, or `http` to this computer, with
/// no sign-in in the address and no link-local or metadata address behind it.
pub(crate) fn destination(text: &str) -> Option<Url> {
    let url = Url::parse(text.trim()).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || !crate::agent_browser::web_address(&url)
    {
        return None;
    }
    let loopback = match url.host()? {
        url::Host::Domain(name) => name == "localhost" || name.ends_with(".localhost"),
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    match url.scheme() {
        "https" => {}
        "http" if loopback => return Some(url),
        _ => return None,
    }
    // A name can stand for an address that must not be reached.
    if let Some(url::Host::Domain(name)) = url.host()
        && let Ok(addresses) = (name, url.port_or_known_default()?).to_socket_addrs()
        && addresses
            .into_iter()
            .any(|a| crate::agent_browser::link_local(a.ip()))
    {
        return None;
    }
    Some(url)
}

/// The configuration `curl` reads for one request.
pub(crate) fn curl_config(
    method: &str,
    url: &Url,
    headers: &[(String, String)],
    body: Option<&str>,
) -> Result<String, String> {
    let mut config = format!("url = {}\n", quoted(url.as_str()));
    let mut line = |name: &str, value: &str| {
        config.push_str(&format!("{name} = {}\n", quoted(value)));
    };
    line("request", method);
    for (name, value) in headers {
        if name.contains(char::is_control) || value.contains(char::is_control) {
            return Err("A header has characters that can't be sent.".into());
        }
        line("header", &format!("{name}: {value}"));
    }
    if let Some(body) = body {
        if body.contains(['\r', '\n']) {
            return Err("The request can't be sent.".into());
        }
        line("data-raw", body);
    }
    Ok(config)
}

/// `curl` for `url`, reading its configuration from stdin. No redirect is followed.
pub(crate) fn curl(url: &Url, timeout: Duration) -> Command {
    let mut command = Command::new(if std::path::Path::new("/usr/bin/curl").is_file() {
        "/usr/bin/curl"
    } else {
        "curl"
    });
    // `-q` first: no user curlrc.
    command.args(["-q", "--silent", "--globoff", "--include", "--config", "-"]);
    command.args(["--proto", &format!("={}", url.scheme())]);
    // This computer is never reached through a proxy, which would see the token.
    command.args(["--noproxy", "localhost,127.0.0.1,::1"]);
    command.args(["--max-time", &timeout.as_secs().to_string()]);
    command
}

/// The status and headers at the start of `--include` output.
pub(crate) fn read_head(input: &mut impl std::io::BufRead) -> Option<(u16, Vec<(String, String)>)> {
    loop {
        let mut line = String::new();
        if (&mut *input).take(8192).read_line(&mut line).ok()? == 0 {
            return None;
        }
        let status: u16 = line.split_whitespace().nth(1)?.parse().ok()?;
        let mut headers = Vec::new();
        loop {
            line.clear();
            if (&mut *input).take(16 * 1024).read_line(&mut line).ok()? == 0 || headers.len() > 100
            {
                return None;
            }
            let Some((name, value)) = line.trim_end().split_once(':') else {
                break;
            };
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
        // "100 Continue" and a proxy's own greeting come before the answer.
        if status >= 200 && !(status == 200 && headers.is_empty()) {
            return Some((status, headers));
        }
    }
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Value,
}

fn http(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
) -> Result<Answer, String> {
    let url = destination(url).ok_or("Perihelion does not send a sign-in to that address.")?;
    let config = curl_config(method, &url, headers, body)?;
    let mut command = curl(&url, TIMEOUT);
    command.args(["--max-filesize", &ANSWER_BYTES.to_string()]);
    let out = run(
        "The sign-in server",
        &mut command,
        Some(config.into_bytes()),
        TIMEOUT + Duration::from_secs(2),
        ANSWER_BYTES,
    )?;
    let mut text = out.stdout.as_slice();
    let Some((status, headers)) = read_head(&mut text) else {
        return Err("The sign-in server couldn't be reached.".into());
    };
    Ok(Answer {
        status,
        headers,
        body: serde_json::from_slice(text).unwrap_or_default(),
    })
}

fn metadata(url: &str) -> Option<Value> {
    let accept = [("Accept".to_owned(), "application/json".to_owned())];
    let answer = http("GET", url, &accept, None).ok()?;
    (answer.status == 200 && answer.body.is_object()).then_some(answer.body)
}

/// Equal as identifiers (RFC 8414 and 9728), a trailing slash aside.
fn same(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

/// The resource metadata a server names in its refusal (RFC 9728 §5.1), only on
/// its own origin.
fn challenged_metadata(resource: &Url) -> Option<Value> {
    let answer = http("GET", resource.as_str(), &[], None).ok()?;
    let challenge = answer
        .headers
        .iter()
        .find(|(name, _)| name == "www-authenticate")?;
    let named = challenge.1.split("resource_metadata=\"").nth(1)?;
    let named = destination(named.split('"').next()?)?;
    (answer.status == 401 && origin(&named) == origin(resource))
        .then(|| metadata(named.as_str()))
        .flatten()
}

/// RFC 9728 resource metadata, then RFC 8414 server metadata; `None` when the
/// server takes no OAuth.
fn discover(url: &str) -> Option<Discovery> {
    let resource = destination(url)?;
    let path = |url: &Url| url.path().trim_end_matches('/').to_owned();
    let at = |url: &Url, well_known: &str, path: &str| {
        metadata(&format!("{}/.well-known/{well_known}{path}", origin(url)))
    };
    let protected = at(&resource, "oauth-protected-resource", &path(&resource))
        .or_else(|| at(&resource, "oauth-protected-resource", ""))
        .or_else(|| challenged_metadata(&resource));
    // A document naming another resource describes some other server.
    if let Some(named) = protected.as_ref().and_then(|p| p["resource"].as_str())
        && !same(named, url)
    {
        return None;
    }
    let issuer = protected
        .as_ref()
        .and_then(|p| p["authorization_servers"][0].as_str())
        .map_or_else(|| origin(&resource), str::to_owned);
    let issuer = destination(&issuer)?;
    let issuer_path = path(&issuer);
    let server = at(&issuer, "oauth-authorization-server", &issuer_path)
        .or_else(|| at(&issuer, "openid-configuration", &issuer_path))
        .or_else(|| {
            (!issuer_path.is_empty())
                .then(|| {
                    metadata(&format!(
                        "{}{issuer_path}/.well-known/openid-configuration",
                        origin(&issuer)
                    ))
                })
                .flatten()
        })?;
    // The document must name the issuer it was read for (RFC 8414 §3.3).
    let issuer = issuer.to_string();
    if !same(server["issuer"].as_str()?, &issuer) {
        return None;
    }
    let endpoint = |name: &str| Some(destination(server[name].as_str()?)?.to_string());
    let strings = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    };
    let methods = strings(&server["token_endpoint_auth_methods_supported"]);
    Some(Discovery {
        issuer,
        authorization_endpoint: endpoint("authorization_endpoint")?,
        token_endpoint: endpoint("token_endpoint")?,
        registration_endpoint: endpoint("registration_endpoint"),
        scopes: protected
            .as_ref()
            .map_or_else(Vec::new, |p| strings(&p["scopes_supported"])),
        // Without a list the server takes `client_secret_basic` (RFC 8414 §2).
        basic_auth: methods.iter().all(|m| m != "client_secret_post"),
    })
}

impl Configured {
    /// Where a client from the settings may sign in: the issuer named there,
    /// else, when it has a secret, only the server's own origin.
    fn issuer_allowed(&self, server_url: &str, issuer: &str) -> bool {
        if !self.issuer.is_empty() {
            return same(&self.issuer, issuer);
        }
        self.secret.is_none() || same_origin(server_url, issuer)
    }

    /// A secret from the settings goes only to the issuer's origin or to the
    /// exact token endpoint named there.
    fn endpoint_trusted(&self, issuer: &str, endpoint: &str) -> bool {
        if !self.token_endpoint.is_empty() {
            return Url::parse(&self.token_endpoint).is_ok_and(|u| u.as_str() == endpoint);
        }
        self.secret.is_none() || same_origin(issuer, endpoint)
    }
}

fn same_origin(a: &str, b: &str) -> bool {
    Url::parse(a)
        .and_then(|a| Url::parse(b).map(|b| origin(&a) == origin(&b)))
        .unwrap_or(false)
}

fn form(fields: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish()
}

fn base64url(bytes: &[u8]) -> String {
    crate::voice::base64_encode(bytes)
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_owned()
}

fn random() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Tokens from a token endpoint's answer.
struct Tokens {
    access: String,
    refresh: Option<String>,
    expires_at: Option<u64>,
}

/// Why a token request failed: the message, and whether the grant is gone.
struct Refused {
    message: String,
    gone: bool,
}

fn token_request<'a>(
    name: &str,
    endpoint: &str,
    mut fields: Vec<(&'a str, &'a str)>,
    client_id: &'a str,
    secret: Option<&'a str>,
    basic_auth: bool,
) -> Result<Tokens, Refused> {
    let refused = |message: String| Refused {
        message,
        gone: false,
    };
    let mut headers = vec![
        ("Accept".to_owned(), "application/json".to_owned()),
        (
            "Content-Type".to_owned(),
            "application/x-www-form-urlencoded".to_owned(),
        ),
    ];
    fields.push(("client_id", client_id));
    match secret {
        Some(secret) if basic_auth => {
            let encode = |text: &str| {
                url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>()
            };
            let pair = format!("{}:{}", encode(client_id), encode(secret));
            headers.push((
                "Authorization".to_owned(),
                format!("Basic {}", crate::voice::base64_encode(pair.as_bytes())),
            ));
        }
        Some(secret) => fields.push(("client_secret", secret)),
        None => {}
    }
    let answer = http("POST", endpoint, &headers, Some(&form(&fields)))
        .map_err(|_| refused(format!("Couldn't reach {name}'s sign-in server.")))?;
    if answer.status == 200
        && let Some(access) = answer.body["access_token"].as_str()
        && !access.contains(char::is_control)
    {
        return Ok(Tokens {
            access: access.to_owned(),
            refresh: answer.body["refresh_token"].as_str().map(str::to_owned),
            expires_at: answer.body["expires_in"]
                .as_u64()
                .map(|secs| now().saturating_add(secs)),
        });
    }
    // Only the standard codes: some descriptions repeat the request.
    let code = answer.body["error"].as_str().filter(|code| {
        [
            "invalid_request",
            "invalid_client",
            "invalid_grant",
            "unauthorized_client",
            "unsupported_grant_type",
            "invalid_scope",
            "access_denied",
            "server_error",
            "temporarily_unavailable",
        ]
        .contains(code)
    });
    Err(Refused {
        gone: matches!(answer.status, 400 | 401) && code == Some("invalid_grant"),
        message: match code {
            Some("invalid_client") => {
                format!("{name} didn't accept the client. Check its client ID and secret.")
            }
            Some(code) => format!("{name} didn't accept the sign-in ({code}). Start again."),
            None => format!("{name} didn't accept the sign-in. Start again."),
        },
    })
}

/// Name and address: two projects can give one name different servers.
fn account(server: &McpServerConfig) -> String {
    let key = format!("{}\0{}", server.name, server.url);
    format!("mcp-oauth/{}", &crate::sha256::hex(key.as_bytes())[..32])
}

impl Engine {
    fn grant_account(&self, server: &McpServerConfig) -> String {
        format!("{}:{}", self.inner.data_dir.display(), account(server))
    }

    fn configured_client(&self, server: &McpServerConfig) -> Result<Configured, String> {
        let Some(oauth) = server.oauth.as_ref().filter(|o| !o.client_id.is_empty()) else {
            return Ok(Configured::default());
        };
        let scope = crate::mcp_config::oauth_scope(&server.id);
        let secret = self
            .load_vars(&scope, &oauth.client_secret)
            .map_err(|e| e.to_string())?
            .pop()
            .map(|(_, value)| crate::mcp_config::fill_from_environment(&value))
            .transpose()?
            .filter(|secret| !secret.is_empty());
        Ok(Configured {
            id: oauth.client_id.clone(),
            secret,
            issuer: oauth.issuer.trim().to_owned(),
            token_endpoint: oauth.token_endpoint.trim().to_owned(),
        })
    }

    /// The saved sign-in, if it still fits the server and its client.
    fn grant(&self, server: &McpServerConfig) -> Option<Grant> {
        let saved = self.inner.secrets.get(&self.grant_account(server)).ok()??;
        let grant: Grant = serde_json::from_str(&saved).ok()?;
        if grant.url != server.url {
            return None;
        }
        let client = self.configured_client(server).ok()?;
        let fits = client.endpoint_trusted(&grant.issuer, &grant.token_endpoint)
            && if grant.configured_client {
                client.id == grant.client_id && client.issuer_allowed(&server.url, &grant.issuer)
            } else {
                client.id.is_empty()
            };
        fits.then_some(grant)
    }

    fn save_grant(&self, server: &McpServerConfig, grant: &Grant) -> Result<(), String> {
        let text = serde_json::to_string(grant).map_err(|_| "unreadable".to_owned())?;
        self.inner
            .secrets
            .set(&self.grant_account(server), &text)
            .map_err(|_| format!("Couldn't save the sign-in to {}.", server.name))
    }

    /// Whether Perihelion holds a sign-in the server can use. Reads the Keychain.
    pub fn mcp_signed_in(&self, server: &McpServerConfig) -> bool {
        self.grant(server).is_some_and(|grant| {
            grant.refresh_token.is_some() || grant.expires_at.is_none_or(|at| at > now())
        })
    }

    /// Forgets the sign-in, and one still waiting for the browser.
    pub fn sign_out_mcp(&self, server: &McpServerConfig) -> Result<(), String> {
        let account = self.grant_account(server);
        let renewing = self.renewal_lock(&account);
        let _renewing = lock(&renewing);
        if let Some(waiting) = lock(&self.inner.sign_ins.waiting).remove(&account) {
            waiting.store(true, Ordering::SeqCst);
        }
        self.inner
            .secrets
            .delete(&account)
            .map_err(|_| format!("Couldn't sign out of {}.", server.name))
    }

    fn renewal_lock(&self, account: &str) -> Arc<Mutex<()>> {
        lock(&self.inner.sign_ins.renewing)
            .entry(account.to_owned())
            .or_default()
            .clone()
    }

    /// An access token to send now, renewed when it runs out or when the server
    /// just `refused` it. Blocking.
    // shortcut: renewed when used, not ahead of time; a refresh token a server
    // drops after idling needs a new sign-in.
    pub(crate) fn mcp_token(
        &self,
        server: &McpServerConfig,
        refused: Option<&str>,
    ) -> Option<String> {
        let account = self.grant_account(server);
        let renewing = self.renewal_lock(&account);
        let _renewing = lock(&renewing);
        let mut grant = self.grant(server)?;
        let rejected = refused == Some(grant.access_token.as_str());
        let due = grant
            .expires_at
            .is_some_and(|at| at <= now().saturating_add(REFRESH_MARGIN));
        if !rejected && !due {
            return Some(grant.access_token);
        }
        let still = !rejected && grant.expires_at.is_some_and(|at| at > now());
        let Some(refresh) = grant.refresh_token.clone() else {
            if still {
                return Some(grant.access_token);
            }
            let _ = self.inner.secrets.delete(&account);
            return None;
        };
        let secret = grant.issued_secret.clone().or_else(|| {
            grant
                .configured_client
                .then(|| self.configured_client(server).ok()?.secret)
                .flatten()
        });
        let answer = token_request(
            &server.name,
            &grant.token_endpoint,
            vec![
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh),
                ("resource", &server.url),
            ],
            &grant.client_id,
            secret.as_deref(),
            grant.basic_auth,
        );
        match answer {
            Ok(tokens) => {
                grant.access_token = tokens.access.clone();
                grant.refresh_token = tokens.refresh.or(Some(refresh));
                grant.expires_at = tokens.expires_at;
                if let Err(error) = self.save_grant(server, &grant) {
                    log::warn!("{error}");
                }
                Some(tokens.access)
            }
            // Only a refused grant is forgotten; an outage keeps it for later.
            Err(refused) if still => {
                log::warn!("{}", refused.message);
                Some(grant.access_token)
            }
            Err(refused) => {
                if refused.gone {
                    let _ = self.inner.secrets.delete(&account);
                }
                None
            }
        }
    }

    /// Whether the server answers "sign in first" and says how. Blocking.
    /// `own` are the server's headers, which may be what lets it in.
    pub(crate) fn mcp_needs_sign_in(
        &self,
        server: &McpServerConfig,
        own: &[(String, String)],
    ) -> bool {
        let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "Perihelion", "version": env!("CARGO_PKG_VERSION")}}});
        let mut headers = vec![
            (
                "Accept".to_owned(),
                "application/json, text/event-stream".to_owned(),
            ),
            ("Content-Type".to_owned(), "application/json".to_owned()),
        ];
        headers.extend(own.iter().cloned());
        http("POST", &server.url, &headers, Some(&hello.to_string()))
            .is_ok_and(|answer| answer.status == 401)
            && discover(&server.url).is_some()
    }

    /// Prepares a sign-in to `server`: the page to open, and a loopback port
    /// its answer comes back to. A newer one replaces it. Blocking.
    pub fn start_mcp_sign_in(&self, server: &McpServerConfig) -> Result<McpSignIn, String> {
        let name = &server.name;
        if server.url.is_empty() {
            return Err(format!("{name} runs locally; it has no sign-in."));
        }
        let account = self.grant_account(server);
        let cancelled = Arc::new(AtomicBool::new(false));
        if let Some(older) = lock(&self.inner.sign_ins.waiting).insert(account, cancelled.clone()) {
            older.store(true, Ordering::SeqCst);
        }
        let discovery = discover(&server.url)
            .ok_or_else(|| format!("{name} doesn't offer an OAuth sign-in."))?;
        let client = self.configured_client(server)?;
        let distrusted = || {
            format!(
                "{name} sends its sign-in to a server it doesn't trust. Set its OAuth issuer and \
                 token endpoint to trust them."
            )
        };
        if !client.endpoint_trusted(&discovery.issuer, &discovery.token_endpoint) {
            return Err(distrusted());
        }
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .map_err(|_| "Perihelion couldn't open a port for the answer.".to_owned())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let configured_client = !client.id.is_empty();
        let (client_id, issued_secret) = if configured_client {
            if !client.issuer_allowed(&server.url, &discovery.issuer) {
                return Err(distrusted());
            }
            (client.id, None)
        } else {
            let Some(endpoint) = &discovery.registration_endpoint else {
                return Err(format!(
                    "{name} needs a client you register with it. Add its client ID (and secret) \
                     to the server."
                ));
            };
            let body = json!({
                "client_name": "Perihelion",
                "redirect_uris": [redirect],
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            });
            let headers = [("Content-Type".to_owned(), "application/json".to_owned())];
            let answer = http("POST", endpoint, &headers, Some(&body.to_string()))?;
            let id = answer.body["client_id"]
                .as_str()
                .ok_or_else(|| format!("{name} didn't register Perihelion as a client."))?;
            (
                id.to_owned(),
                answer.body["client_secret"].as_str().map(str::to_owned),
            )
        };
        let (verifier, state) = (random(), random());
        let mut url = Url::parse(&discovery.authorization_endpoint).map_err(|e| e.to_string())?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", &client_id)
                .append_pair("redirect_uri", &redirect)
                .append_pair("state", &state)
                .append_pair(
                    "code_challenge",
                    &base64url(&crate::sha256::digest(verifier.as_bytes())),
                )
                .append_pair("code_challenge_method", "S256")
                .append_pair("resource", &server.url);
            if !discovery.scopes.is_empty() {
                query.append_pair("scope", &discovery.scopes.join(" "));
            }
        }
        // Google gives a refresh token only when asked for offline access.
        if url.host_str().is_some_and(|h| h.ends_with("google.com")) {
            url.query_pairs_mut()
                .append_pair("access_type", "offline")
                .append_pair("prompt", "consent");
        }
        Ok(McpSignIn {
            url: url.into(),
            server: server.clone(),
            listener,
            redirect,
            state,
            verifier,
            client_id,
            issued_secret,
            configured_client,
            discovery,
            cancelled,
        })
    }

    /// Waits for the browser's answer and saves the tokens. Blocking, up to
    /// ten minutes.
    pub fn finish_mcp_sign_in(&self, attempt: McpSignIn) -> Result<(), String> {
        let name = attempt.server.name.clone();
        let again = || format!("Start the sign-in to {name} again.");
        attempt
            .listener
            .set_nonblocking(true)
            .map_err(|e| e.to_string())?;
        let deadline = Instant::now() + SIGN_IN_LIMIT;
        loop {
            if attempt.cancelled.load(Ordering::SeqCst) || Instant::now() > deadline {
                return Err(again());
            }
            let Ok((stream, _)) = attempt.listener.accept() else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            let Some(query) = callback(&stream) else {
                respond(&stream, 404, "Not found");
                continue;
            };
            // Anything else on this computer may knock; only the right answer counts.
            if query("state").as_deref() != Some(&attempt.state) {
                respond(&stream, 400, "That answer is not from this sign-in.");
                continue;
            }
            let result = self.redeem(&attempt, &query);
            match &result {
                Ok(()) => respond(&stream, 200, "Signed in. You can close this tab."),
                Err(why) => respond(&stream, 200, why),
            }
            return result;
        }
    }

    fn redeem(
        &self,
        attempt: &McpSignIn,
        query: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(), String> {
        let server = &attempt.server;
        let name = &server.name;
        if query("iss").is_some_and(|iss| !same(&iss, &attempt.discovery.issuer)) {
            return Err(format!("{name} answered from another sign-in server."));
        }
        let Some(code) = query("code") else {
            return Err(match query("error").as_deref() {
                Some("access_denied") => format!("The sign-in to {name} was declined."),
                _ => format!("{name} didn't finish the sign-in. Start again."),
            });
        };
        let client = self.configured_client(server)?;
        let secret = attempt
            .issued_secret
            .clone()
            .or_else(|| attempt.configured_client.then_some(client.secret).flatten());
        let tokens = token_request(
            name,
            &attempt.discovery.token_endpoint,
            vec![
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &attempt.redirect),
                ("code_verifier", &attempt.verifier),
                ("resource", &server.url),
            ],
            &attempt.client_id,
            secret.as_deref(),
            attempt.discovery.basic_auth,
        )
        .map_err(|refused| refused.message)?;
        let grant = Grant {
            access_token: tokens.access,
            refresh_token: tokens.refresh,
            expires_at: tokens.expires_at,
            token_endpoint: attempt.discovery.token_endpoint.clone(),
            client_id: attempt.client_id.clone(),
            issued_secret: attempt.issued_secret.clone(),
            configured_client: attempt.configured_client,
            issuer: attempt.discovery.issuer.clone(),
            basic_auth: attempt.discovery.basic_auth,
            url: server.url.clone(),
        };
        let renewing = self.renewal_lock(&self.grant_account(server));
        let _renewing = lock(&renewing);
        // A sign-out or a newer sign-in may have come while this one ran.
        if attempt.cancelled.load(Ordering::SeqCst) {
            return Err(format!("Start the sign-in to {name} again."));
        }
        self.save_grant(server, &grant)?;
        // "Don't ask again" holds until the server is signed in once more.
        let dismissed = &server.name;
        let _ = self.update_settings(|settings| {
            settings
                .dismissed_mcp_sign_ins
                .retain(|name| name != dismissed);
        });
        Ok(())
    }
}

/// The query of a `GET /callback` request.
fn callback(stream: &TcpStream) -> Option<impl Fn(&str) -> Option<String>> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut line = String::new();
    BufReader::new(stream.take(16 * 1024))
        .read_line(&mut line)
        .ok()?;
    let target = line.strip_prefix("GET ")?.split_whitespace().next()?;
    let url = Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    let answered = url.path() == "/callback";
    answered.then_some(move |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    })
}

fn respond(mut stream: &TcpStream, status: u16, text: &str) {
    let text: String = text
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | '&'))
        .collect();
    let body = format!("<!doctype html><meta charset=utf-8><title>Perihelion</title><p>{text}</p>");
    let _ = write!(
        stream,
        "HTTP/1.1 {status} \r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
}

#[cfg(all(test, unix))]
pub(crate) mod tests;
