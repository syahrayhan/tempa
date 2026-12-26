//! What `perihelion policy` prints and writes, as T3 Code's `t3 policy`: checking
//! a draft, describing a policy, signing one and making its macOS profile.

use std::path::Path;

use serde_json::Value;

use super::{ManagedPolicy, NOT_MANAGEABLE, native, remote, resolve};
use crate::settings::AppSettings;

/// The policy of a sample profile.
pub const POLICY_SAMPLE: &str = r#"{"schemaVersion": 1, "organization": "Example Corp",
 "limits": {"maxRuntimeMode": "auto-accept-edits"}}"#;

/// A draft at `file`, which anybody may own.
fn draft(file: &Path) -> Result<ManagedPolicy, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("No policy file at {}.", file.display()));
        }
        Err(error) => return Err(format!("Can't read {}: {error}.", file.display())),
    };
    let mut policy = ManagedPolicy::parse(&text)
        .map_err(|why| format!("The policy at {} {why}.", file.display()))?;
    policy.source = file.display().to_string();
    Ok(policy)
}

/// The draft at `file`, or the published policy it points at, checked.
///
/// # Errors
/// What keeps this build from enforcing it.
pub fn policy_check(file: &Path) -> Result<ManagedPolicy, String> {
    resolve(draft(file)?, file, None, false, &remote::download).map_err(|error| error.to_string())
}

/// The draft at `file` signed for `url` with the PEM key `key`.
///
/// # Errors
/// When the draft or the key is unusable.
pub fn sign_policy(file: &Path, key: &str, url: &str) -> Result<String, String> {
    let policy = draft(file)?;
    if policy.remote.is_some() {
        return Err(format!(
            "{} points at a remote policy. Sign the policy to publish there instead.",
            file.display()
        ));
    }
    remote::sign(&policy.document, url, key)
}

/// A device configuration profile with the draft at `file`, else the sample.
///
/// # Errors
/// When the draft is unusable or holds what a profile cannot.
pub fn policy_profile(file: Option<&Path>) -> Result<String, String> {
    // A pointer goes in as it is; only what it points at is a policy to vet.
    let policy = match file {
        Some(file) => draft(file)?,
        None => ManagedPolicy::parse(POLICY_SAMPLE).map_err(|why| format!("The sample {why}."))?,
    };
    native::profile(&policy.document)
}

fn leaves(path: &str, value: &Value, out: &mut Vec<(String, Value)>) {
    match value.as_object().filter(|map| !map.is_empty()) {
        Some(map) => {
            for (key, value) in map {
                leaves(&format!("{path}.{key}"), value, out);
            }
        }
        None => out.push((path.to_owned(), value.clone())),
    }
}

/// Every setting a policy can manage, with its default.
pub fn manageable_settings() -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let defaults = serde_json::to_value(AppSettings::default()).unwrap_or_default();
    for (key, value) in defaults.as_object().into_iter().flatten() {
        // `managed_launch` follows from the limits.
        if !NOT_MANAGEABLE.contains(&key.as_str()) && key != "managed_launch" {
            leaves(key, value, &mut out);
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

impl ManagedPolicy {
    /// What `perihelion policy show` and `check` print.
    pub fn described(&self) -> String {
        let mut lines = vec![format!(
            "Managed by {} ({}, fingerprint {}).",
            self.organization(),
            self.source(),
            self.fingerprint()
        )];
        if let Some(url) = self.support_url() {
            lines.push(format!("Support: {url}"));
        }
        lines.push(String::new());
        let settings = &self.settings;
        lines.push(if settings.is_empty() {
            "No managed settings.".to_owned()
        } else {
            "Settings:".to_owned()
        });
        for (path, managed) in settings {
            let kind = if managed.locked { "locked" } else { "default" };
            lines.push(format!("  {path} = {} ({kind})", managed.value));
        }
        if let Some(limits) = self.document.get("limits")
            && let Ok(limits) = serde_json::to_string_pretty(limits)
        {
            lines.extend([String::new(), "Limits:".to_owned(), limits]);
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sample_makes_a_profile_and_only_manageable_settings_are_listed() {
        assert!(
            policy_profile(None)
                .unwrap()
                .contains("<string>Example Corp</string>")
        );
        let settings = manageable_settings();
        assert!(settings.iter().any(|(path, _)| path == "auto_pull"));
        assert!(!settings.iter().any(|(path, _)| {
            let first = path.split('.').next().unwrap_or_default();
            NOT_MANAGEABLE.contains(&first) || first == "managed_launch"
        }));
    }
}
