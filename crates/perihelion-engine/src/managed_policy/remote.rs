//! A policy hosted on the web, by T3 Code's rules: the file an administrator
//! deploys names an `https` address and the Ed25519 keys that may sign what is
//! there, a JWT whose `aud` is that address. The signature stops edits of the
//! saved copy, and `aud` stops another address's policy being swapped in.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::mcp_gateway::apps::base64_decode;
use crate::voice::base64_encode;

/// T3 Code's, so that one signed policy can serve both.
const TYP: &str = "t3-managed-policy+jwt";
/// The start waits for this, so a host that is away gives way to the saved copy.
const TIMEOUT: Duration = Duration::from_secs(5);
const MOST_BYTES: u64 = 1024 * 1024;
/// The copy of the last policy that verified, in the data folder.
pub(super) const SAVED_NAME: &str = "managed-policy.jwt";

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Remote {
    url: String,
    public_keys: Vec<String>,
    /// `false` starts unrestricted with neither a download nor a saved copy.
    #[serde(default)]
    required: Option<bool>,
}

impl Remote {
    pub(super) fn check(&self) -> Result<(), String> {
        check_url(&self.url)?;
        if self.public_keys.is_empty() || self.public_keys.iter().any(|k| k.trim().is_empty()) {
            return Err("has a remote with no publicKeys".into());
        }
        Ok(())
    }

    pub(super) fn url(&self) -> &str {
        &self.url
    }

    pub(super) fn required(&self) -> bool {
        self.required != Some(false)
    }

    /// The keys that are Ed25519 public keys in PEM form. A typo in a new key
    /// must not disable the one it will replace.
    fn keys(&self) -> Vec<Vec<u8>> {
        let keys: Vec<_> = self
            .public_keys
            .iter()
            .filter_map(|p| public_key(p))
            .collect();
        if keys.len() < self.public_keys.len() {
            log::warn!("ignoring managed policy keys that are not Ed25519 PEM public keys");
        }
        keys
    }
}

/// An `https` address with a host.
pub(super) fn check_url(url: &str) -> Result<(), String> {
    let host = url
        .get(..8)
        .filter(|scheme| scheme.eq_ignore_ascii_case("https://"))
        .map(|_| &url[8..]);
    let bad = url.chars().any(|c| c.is_whitespace() || c.is_control());
    match host {
        Some(host) if !host.is_empty() && !host.starts_with('/') && !bad => Ok(()),
        _ => Err("has a remote url that is not an https URL".into()),
    }
}

/// `url` without what could be a secret, for messages.
pub(super) fn shown(url: &str) -> String {
    let url = url.split(['?', '#']).next().unwrap_or_default();
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            let host = host.rsplit('@').next().unwrap_or_default();
            format!("{scheme}://{host}{path}")
        }
        None => url.to_owned(),
    }
}

/// The bytes of the PEM block `label`.
fn der(pem: &str, label: &str) -> Option<Vec<u8>> {
    let body = pem
        .trim()
        .strip_prefix(&format!("-----BEGIN {label}-----"))?
        .strip_suffix(&format!("-----END {label}-----"))?;
    base64_decode(&body.split_whitespace().collect::<String>())
}

/// The key of an Ed25519 `SubjectPublicKeyInfo`.
fn public_key(pem: &str) -> Option<Vec<u8>> {
    const HEAD: [u8; 12] = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    let der = der(pem, "PUBLIC KEY")?;
    let key = der.strip_prefix(&HEAD)?;
    (key.len() == 32).then(|| key.to_vec())
}

fn base64url(bytes: &[u8]) -> String {
    base64_encode(bytes)
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_owned()
}

/// The policy `token` holds for `url`, as JSON, when one of `keys` signed it.
fn verify(token: &str, url: &str, keys: &[Vec<u8>]) -> Result<String, String> {
    let unsigned = || "it is not signed for this URL by a pinned key".to_owned();
    let parts: Vec<&str> = token.trim().split('.').collect();
    let [header, claims, signature] = parts[..] else {
        return Err(unsigned());
    };
    let decoded =
        |part: &str| -> Option<Value> { serde_json::from_slice(&base64_decode(part)?).ok() };
    let head = decoded(header).ok_or_else(unsigned)?;
    let typ = head["typ"].as_str().unwrap_or("").to_ascii_lowercase();
    if head["alg"] != "EdDSA"
        || typ.strip_prefix("application/").unwrap_or(&typ) != TYP
        || !head["crit"].is_null()
    {
        return Err(unsigned());
    }
    let signature = base64_decode(signature).ok_or_else(unsigned)?;
    let signed = format!("{header}.{claims}");
    if !keys.iter().any(|key| {
        UnparsedPublicKey::new(&ED25519, key)
            .verify(signed.as_bytes(), &signature)
            .is_ok()
    }) {
        return Err(unsigned());
    }
    let Some(Value::Object(mut claims)) = decoded(claims) else {
        return Err(unsigned());
    };
    let aud = claims.shift_remove("aud").ok_or_else(unsigned)?;
    let for_url = match &aud {
        Value::Array(list) => list.iter().any(|a| a == url),
        one => one == url,
    };
    if !for_url {
        return Err(unsigned());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    if claims
        .get("exp")
        .and_then(Value::as_f64)
        .is_some_and(|exp| exp <= now)
    {
        return Err("it has expired".into());
    }
    // Any other claim, `exp` too, is a key the policy does not have, and refused
    // where the policy is read.
    Ok(Value::Object(claims).to_string())
}

/// The file to publish at `url`: `document` signed with the PKCS#8 PEM Ed25519
/// private key `key`.
pub(super) fn sign(document: &Value, url: &str, key: &str) -> Result<String, String> {
    check_url(url).map_err(|_| "--url needs an https URL.".to_owned())?;
    let pair = der(key, "PRIVATE KEY")
        .and_then(|der| Ed25519KeyPair::from_pkcs8_maybe_unchecked(&der).ok())
        .ok_or("The key is not an Ed25519 private key in PKCS#8 PEM form.")?;
    let mut claims = document.clone();
    claims["aud"] = json!(url);
    let part = |value: &Value| base64url(value.to_string().as_bytes());
    let signed = format!(
        "{}.{}",
        part(&json!({"alg": "EdDSA", "typ": TYP})),
        part(&claims)
    );
    let signature = pair.sign(signed.as_bytes());
    Ok(format!("{signed}.{}", base64url(signature.as_ref())))
}

/// Downloads once per run: the app reads its policy more than once as it starts.
pub(super) fn download(url: &str) -> Result<String, String> {
    static DONE: Mutex<BTreeMap<String, Result<String, String>>> = Mutex::new(BTreeMap::new());
    let mut done = DONE.lock().unwrap_or_else(PoisonError::into_inner);
    done.entry(url.to_owned())
        .or_insert_with(|| perihelion_git::fetch_public(url, MOST_BYTES, TIMEOUT))
        .clone()
}

/// The verified policy at `remote`, as `parse` reads it: what `fetch` gets, else
/// the copy in `saved`. With `saved` the copy is kept and fallen back on; without
/// it, as for a draft being checked, what is wrong is reported. `saved_first`
/// downloads only without a copy that verifies, as a helper of the app does.
pub(super) fn published<T>(
    remote: &Remote,
    saved: Option<&Path>,
    saved_first: bool,
    fetch: &dyn Fn(&str) -> Result<String, String>,
    parse: &dyn Fn(&str) -> Result<T, String>,
) -> Result<T, String> {
    let keys = remote.keys();
    if keys.is_empty() {
        return Err("none of its publicKeys is an Ed25519 public key in PEM form".into());
    }
    let read = |token: &str| verify(token, &remote.url, &keys).and_then(|text| parse(&text));
    if saved_first && let Some(copy) = saved.and_then(|s| read_saved(s).and_then(|t| read(&t)).ok())
    {
        return Ok(copy);
    }
    let downloaded = fetch(&remote.url)
        .map_err(|why| format!("it cannot be downloaded ({why})"))
        .and_then(|token| read(&token).map(|policy| (policy, token)));
    match downloaded {
        Ok((policy, token)) => {
            if let Some(saved) = saved
                && let Err(error) = save(saved, &token)
            {
                log::warn!("couldn't save the managed policy: {error}");
            }
            Ok(policy)
        }
        Err(why) => {
            let Some(saved) = saved else { return Err(why) };
            let copy = read_saved(saved)
                .and_then(|token| read(&token))
                .map_err(|_| format!("{why}, and no usable earlier copy is saved"))?;
            log::warn!("using the saved managed policy; the current one is unusable: {why}");
            Ok(copy)
        }
    }
}

fn read_saved(path: &Path) -> Result<String, String> {
    use std::io::Read as _;
    let mut text = String::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MOST_BYTES).read_to_string(&mut text))
        .map_err(|error| error.to_string())?;
    Ok(text)
}

fn save(path: &Path, token: &str) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    // Written aside first, so that a start cut short leaves the old copy.
    let aside = path.with_extension("jwt.new");
    std::fs::write(&aside, token)?;
    std::fs::rename(&aside, path)
}

#[cfg(test)]
mod tests {
    use ring::signature::KeyPair as _;

    use super::*;

    const URL: &str = "https://policy.example.com/p.jwt";

    fn pem(label: &str, bytes: &[u8]) -> String {
        format!(
            "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
            base64_encode(bytes)
        )
    }

    /// A private and a public key in PEM form.
    fn keys() -> (String, String) {
        let random = ring::rand::SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&random).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let mut spki = vec![
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        spki.extend_from_slice(pair.public_key().as_ref());
        (pem("PRIVATE KEY", pkcs8.as_ref()), pem("PUBLIC KEY", &spki))
    }

    #[test]
    fn only_the_pinned_keys_policy_for_this_url_is_taken_and_a_copy_is_kept() {
        let (private, public) = keys();
        let (other, _) = keys();
        let remote = Remote {
            url: URL.into(),
            public_keys: vec!["a typo".into(), public],
            required: None,
        };
        let document = json!({"schemaVersion": 1, "organization": "Org"});
        let token = sign(&document, URL, &private).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let saved = folder.path().join("data").join(SAVED_NAME);
        let parse = |text: &str| Ok(serde_json::from_str::<Value>(text).unwrap());
        let got = |fetched: Result<String, String>, saved: Option<&Path>| {
            published(&remote, saved, false, &|_| fetched.clone(), &parse)
        };

        let away = Err("away".to_owned());
        assert_eq!(
            got(away.clone(), Some(&saved)).unwrap_err(),
            "it cannot be downloaded (away), and no usable earlier copy is saved"
        );
        assert_eq!(got(Ok(token.clone()), Some(&saved)), Ok(document.clone()));
        assert_eq!(got(away, Some(&saved)), Ok(document.clone()));

        for wrong in [
            sign(&document, URL, &other).unwrap(),
            sign(&document, "https://elsewhere.example.com/p", &private).unwrap(),
            "not a token".into(),
        ] {
            // A draft check reports it; the app keeps the last good copy.
            assert!(got(Ok(wrong.clone()), None).is_err());
            assert_eq!(got(Ok(wrong), Some(&saved)), Ok(document.clone()));
        }
        let mut old = document.clone();
        old["exp"] = json!(1);
        let expired = sign(&old, URL, &private).unwrap();
        assert_eq!(got(Ok(expired), None).unwrap_err(), "it has expired");

        // A helper asks the host only without a good copy.
        let asked = |_: &str| -> Result<String, String> { panic!("downloaded again") };
        let helper = published(&remote, Some(&saved), true, &asked, &parse);
        assert_eq!(helper, Ok(document.clone()));
        std::fs::remove_file(&saved).unwrap();
        let again = |_: &str| Ok(token.clone());
        let helper = published(&remote, Some(&saved), true, &again, &parse);
        assert_eq!(helper, Ok(document.clone()));

        // A copy somebody edited is no copy.
        std::fs::write(&saved, sign(&document, URL, &other).unwrap()).unwrap();
        assert!(got(Err("away".into()), Some(&saved)).is_err());
    }

    #[test]
    fn a_pointer_takes_an_https_address_and_keys() {
        for url in ["http://a.example", "https://", "https:///p", "https://a b"] {
            assert!(check_url(url).is_err(), "{url}");
        }
        assert!(check_url("HTTPS://a.example/p?key=1").is_ok());
        assert_eq!(
            shown("https://user:pw@a.example/p?key=1"),
            "https://a.example/p"
        );
    }
}
