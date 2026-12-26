//! Sends what the local diagnostics record to an OpenTelemetry receiver the
//! user runs, over OTLP/HTTP as JSON. Off until switched on. One metric: how
//! many operations ran, by operation, outcome and coarse duration. No text,
//! path or name from the app can be in it, since the events have no field for
//! one. It sends nothing while local collection is off, as nothing is recorded.
//!
//! Who can read what: the receiver gets the counts and the headers. Header
//! values are kept in the secret store and reach `curl` on its stdin, never in
//! its arguments. Plain `http` carries a header only to this computer. No
//! redirect is followed, and the receiver's answer is not read.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Diagnostics, DurationBucket, Event, Operation, Outcome};
use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::secrets::{EnvVar, VarKind};
use crate::settings::AppSettings;
use crate::text_generation::{quoted, run};

const SCOPE: &str = "otlp";
const EVERY: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(10);
const URL_LIMIT: usize = 2000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OtlpExport {
    pub enabled: bool,
    /// Where metrics are posted, such as `http://localhost:4318/v1/metrics`.
    pub endpoint: String,
    /// Request headers; every value is in the secret store.
    pub headers: Vec<EnvVar>,
}

/// Counts not sent yet: at most one entry for each kind of event.
#[derive(Default)]
pub(super) struct Unsent {
    counts: BTreeMap<(Operation, Outcome, DurationBucket), u64>,
    /// When the first of them was recorded.
    since: u128,
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |clock| clock.as_nanos())
}

fn lock(unsent: &Mutex<Unsent>) -> MutexGuard<'_, Unsent> {
    unsent.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Diagnostics {
    pub(super) fn keep_for_export(&self, event: Event) {
        let mut unsent = lock(&self.unsent);
        if unsent.counts.is_empty() {
            unsent.since = now_nanos();
        }
        *unsent
            .counts
            .entry((event.operation, event.outcome, event.duration_bucket))
            .or_default() += 1;
    }

    pub(super) fn drop_unsent(&self) {
        lock(&self.unsent).counts.clear();
    }
}

fn body(unsent: &Unsent) -> Value {
    let text = |key: &str, value: Value| json!({"key": key, "value": {"stringValue": value}});
    let points: Vec<Value> = unsent
        .counts
        .iter()
        .map(|((operation, outcome, duration), count)| {
            json!({
                "attributes": [
                    text("operation", json!(operation)),
                    text("outcome", json!(outcome)),
                    text("duration", json!(duration)),
                ],
                "startTimeUnixNano": unsent.since.to_string(),
                "timeUnixNano": now_nanos().to_string(),
                "asInt": count.to_string(),
            })
        })
        .collect();
    json!({"resourceMetrics": [{
        "resource": {"attributes": [
            text("service.name", json!("perihelion")),
            text("service.version", json!(env!("CARGO_PKG_VERSION"))),
        ]},
        "scopeMetrics": [{
            "scope": {"name": "perihelion.diagnostics"},
            "metrics": [{
                "name": "perihelion.operations",
                "unit": "1",
                // 1 is delta: each send holds what is new.
                "sum": {"aggregationTemporality": 1, "isMonotonic": true, "dataPoints": points},
            }],
        }],
    }]})
}

/// The protocol `curl` may use for `endpoint`, once it is safe to send to.
fn protocol(endpoint: &str) -> Result<&'static str> {
    let refused = |why: &str| Err(Error::Invalid(why.into()));
    let (protocol, rest) = match endpoint.split_once("://") {
        Some(("https", rest)) => ("=https", rest),
        Some(("http", rest)) => ("=http", rest),
        _ => return refused("Enter an http or https address."),
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.is_empty()
        || endpoint.len() > URL_LIMIT
        || endpoint.chars().any(|c| c.is_control() || c == ' ')
    {
        return refused("Enter an http or https address.");
    }
    if host.contains('@') {
        return refused("Put a password in a header, not in the address.");
    }
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    let local = ["localhost", "127.0.0.1", "[::1]"].contains(&name);
    if protocol == "=http" && !local {
        return refused("Use https: what is sent would cross the network unprotected.");
    }
    Ok(protocol)
}

impl Engine {
    /// Saves where to send and whether to.
    pub fn set_otlp_export(&self, enabled: bool, endpoint: &str) -> Result<AppSettings> {
        let endpoint = endpoint.trim().to_owned();
        if enabled || !endpoint.is_empty() {
            protocol(&endpoint)?;
        }
        // Nothing recorded before the choice is sent.
        if let Some(diagnostics) = self.inner.diagnostics.get().and_then(Option::as_ref) {
            diagnostics.drop_unsent();
        }
        self.update_settings(|s| {
            s.otlp.enabled = enabled;
            s.otlp.endpoint = endpoint;
        })
    }

    /// Adds or replaces the header `name`; an empty `value` removes it.
    pub fn set_otlp_header(&self, name: &str, value: &str) -> Result<AppSettings> {
        let name = name.trim();
        let _secrets = self.secrets_write();
        let export = self.settings()?.otlp;
        let old = export.headers;
        let mut rows: Vec<EnvVar> = old
            .iter()
            .filter(|v| !v.name.eq_ignore_ascii_case(name))
            .map(|v| EnvVar {
                value: String::new(),
                keep_saved: true,
                ..v.clone()
            })
            .collect();
        if !value.is_empty() {
            if !export.endpoint.is_empty() {
                protocol(&export.endpoint)?;
            }
            rows.push(EnvVar {
                name: name.to_owned(),
                value: value.to_owned(),
                sensitive: true,
                ..EnvVar::default()
            });
        }
        let rows = self.store_vars(SCOPE, VarKind::Header, &old, rows)?;
        match self.update_settings(|s| s.otlp.headers = rows.clone()) {
            Ok(saved) => {
                self.drop_secrets(SCOPE, &old, &rows);
                self.forget_old_plain_text(&rows);
                Ok(saved)
            }
            Err(error) => {
                self.drop_secrets(SCOPE, &rows, &old);
                Err(error)
            }
        }
    }

    /// Posts `body` to the saved endpoint. Blocks. Errors never hold a header.
    fn post_otlp(&self, export: &OtlpExport, body: &Value) -> Result<()> {
        let protocol = protocol(&export.endpoint)?;
        let headers = self.load_vars(SCOPE, &export.headers)?;
        let mut config = format!("url = {}\n", quoted(&export.endpoint));
        let mut line = |name: &str, value: &str| {
            config.push_str(&format!("{name} = {}\n", quoted(value)));
        };
        line("request", "POST");
        line("header", "Content-Type: application/json");
        for (name, value) in &headers {
            // A reference may have read anything.
            if value.chars().any(char::is_control) {
                return Err(Error::Invalid(format!("{name} can't be sent.")));
            }
            line("header", &format!("{name}: {value}"));
        }
        line("data-raw", &body.to_string());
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
        command.args(["--output", "/dev/null", "--write-out", "%{http_code}"]);
        let out = run(
            "the receiver",
            &mut command,
            Some(config.into_bytes()),
            TIMEOUT + Duration::from_secs(2),
            64,
        )
        .map_err(Error::Invalid)?;
        let status: u16 = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .unwrap_or(0);
        match status {
            200..300 => Ok(()),
            0 => Err(Error::Invalid("Couldn't reach the receiver.".into())),
            status => Err(Error::Invalid(format!(
                "The receiver refused the request (HTTP {status})."
            ))),
        }
    }

    /// Posts an empty export, to see that the receiver takes one. Blocks.
    pub fn test_otlp_export(&self) -> Result<()> {
        let export = self.settings()?.otlp;
        self.post_otlp(&export, &json!({"resourceMetrics": []}))
    }

    /// Sends what was recorded since the last send, when export is on. What
    /// could not be sent waits for the next time. Blocks.
    pub fn send_diagnostics(&self) -> Result<()> {
        let Some(diagnostics) = self.inner.diagnostics.get().and_then(Option::as_ref) else {
            return Ok(());
        };
        let export = self.settings()?.otlp;
        let taken = std::mem::take(&mut *lock(&diagnostics.unsent));
        if !export.enabled || taken.counts.is_empty() {
            return Ok(());
        }
        let sent = self.post_otlp(&export, &body(&taken));
        if sent.is_err() {
            let mut unsent = lock(&diagnostics.unsent);
            unsent.since = taken.since;
            for (kind, count) in taken.counts {
                *unsent.counts.entry(kind).or_default() += count;
            }
        }
        sent
    }

    /// Sends once a minute. Only the desktop calls this.
    pub fn start_diagnostics_export(&self) {
        let engine = self.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(EVERY);
                if let Err(error) = engine.send_diagnostics() {
                    log::warn!("exporting diagnostics failed: {error}");
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// Answers one request with `status` and returns what it was.
    fn receive(status: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/metrics", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            let mut chunk = [0; 4096];
            loop {
                let read = stream.read(&mut chunk).unwrap();
                got.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&got).into_owned();
                let whole = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("Content-Length: "))
                        .and_then(|l| l.parse::<usize>().ok());
                    body.len() >= length.unwrap_or(0)
                });
                if whole || read == 0 {
                    break;
                }
            }
            let answer = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
            stream.write_all(answer.as_bytes()).unwrap();
            String::from_utf8_lossy(&got).into_owned()
        });
        (url, server)
    }

    #[test]
    fn plain_http_goes_to_this_computer_only() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        // With no header to protect, the counts still are.
        for far in [
            "http://collector.example.com/v1/metrics",
            "http://10.0.0.7:4318",
            "http://localhost.example.com",
        ] {
            assert!(engine.set_otlp_export(true, far).is_err(), "{far}");
        }
        for fine in [
            "http://localhost:4318",
            "http://127.0.0.1:4318",
            "http://[::1]:4318",
            "https://collector.example.com",
        ] {
            assert!(engine.set_otlp_export(true, fine).is_ok(), "{fine}");
        }
    }

    #[test]
    fn headers_stay_in_the_secret_store_and_only_counts_are_sent() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine.start_local_diagnostics();
        let diagnostics = engine.inner.diagnostics.get().unwrap().as_ref().unwrap();
        engine
            .set_otlp_header("Authorization", "Bearer very-secret")
            .unwrap();
        // A header must not cross a network unprotected.
        assert!(
            engine
                .set_otlp_export(true, "http://collector.example.com")
                .is_err()
        );
        assert!(engine.set_otlp_export(true, "ftp://x").is_err());
        let raw = engine.store().get_setting("app_settings").unwrap().unwrap();
        assert!(!raw.contains("very-secret"));

        let (url, server) = receive("500 Nope");
        engine.set_otlp_export(true, &url).unwrap();
        diagnostics.keep_for_export(Event {
            utc_minute: None,
            schema: 1,
            utc_day: 1,
            operation: Operation::AgentTurn,
            outcome: Outcome::Failed,
            duration_bucket: DurationBucket::Under2s,
        });
        let error = engine.send_diagnostics().unwrap_err().to_string();
        assert!(error.contains("HTTP 500") && !error.contains("very-secret"));
        server.join().unwrap();

        // What was refused is sent again.
        let (url, server) = receive("200 OK");
        engine
            .update_settings(|s| s.otlp.endpoint = url.clone())
            .unwrap();
        engine.send_diagnostics().unwrap();
        let got = server.join().unwrap();
        assert!(got.contains("Authorization: Bearer very-secret"));
        assert!(got.contains(r#""stringValue":"agent-turn""#), "{got}");
        assert!(got.contains(r#""asInt":"1""#));
        assert!(!got.contains(data.path().to_str().unwrap()));
        // Nothing is left to send, so nothing is.
        engine.send_diagnostics().unwrap();
    }
}
