//! The policy a macOS device configuration profile sets for the app, as T3 Code
//! reads its own: the managed preferences of the app's id, and the profile an
//! administrator deploys to set them.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

/// Where a device profile's preferences for the app land.
pub(super) const PROFILE_PATH: &str =
    "/Library/Managed Preferences/io.github.syahrayhan.perihelion.plist";
const BUNDLE_ID: &str = "io.github.syahrayhan.perihelion";

/// The keys of a plist read as JSON, without the profile's own. No policy key
/// starts with `Payload` or `_`, so dropping them hides no restriction.
fn without_profile_keys(value: Value) -> Value {
    match value {
        Value::Object(mut map) => {
            map.retain(|key, _| !key.starts_with("Payload") && !key.starts_with('_'));
            Value::Object(map)
        }
        other => other,
    }
}

/// Installed preferences hold the policy's keys directly; MCX-style profiles keep
/// them under `Forced[0].mcx_preference_settings`.
fn unwrap_forced(value: Value) -> Value {
    let value = without_profile_keys(value);
    let forced = value
        .as_object()
        .filter(|map| map.len() == 1)
        .and_then(|map| {
            let [one] = &map.get("Forced")?.as_array()?[..] else {
                return None;
            };
            let inner = one.as_object().filter(|one| one.len() == 1)?;
            inner.get("mcx_preference_settings").cloned()
        });
    forced.map_or(value, without_profile_keys)
}

/// The policy in the preferences file at `path`, as JSON; `None` without the file.
/// `owner` alone may write it and its folder.
pub(super) fn read(path: &Path, owner: u32) -> Result<Option<String>, String> {
    if !super::trusted_file(path, owner)? {
        return Ok(None);
    }
    let mut plutil = std::process::Command::new("/usr/bin/plutil");
    plutil.args(["-convert", "json", "-o", "-"]).arg(path);
    let out = perihelion_git::run_with_input(&mut plutil, None, Duration::from_secs(10), 1 << 20)
        .ok()
        .filter(|out| out.status.success())
        .ok_or("can't be read")?;
    let value = serde_json::from_slice(&out.stdout).map_err(|_| "can't be read")?;
    Ok(Some(unwrap_forced(value).to_string()))
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `value` as plist XML. `Err`: the path of a `null`, which a plist cannot hold.
fn plist_value(value: &Value, indent: &str, at: &mut Vec<String>) -> Result<String, Vec<String>> {
    let deeper = format!("{indent}  ");
    Ok(match value {
        Value::Null => return Err(at.clone()),
        Value::Bool(yes) => format!("{indent}<{yes}/>"),
        Value::Number(n) if n.is_f64() => format!("{indent}<real>{n}</real>"),
        Value::Number(n) => format!("{indent}<integer>{n}</integer>"),
        Value::String(text) => format!("{indent}<string>{}</string>", escaped(text)),
        Value::Array(list) if list.is_empty() => format!("{indent}<array/>"),
        Value::Array(list) => {
            let mut rows = Vec::new();
            for (index, item) in list.iter().enumerate() {
                at.push(index.to_string());
                rows.push(plist_value(item, &deeper, at)?);
                at.pop();
            }
            format!("{indent}<array>\n{}\n{indent}</array>", rows.join("\n"))
        }
        Value::Object(map) if map.is_empty() => format!("{indent}<dict/>"),
        Value::Object(map) => {
            let mut rows = Vec::new();
            for (key, item) in map {
                at.push(key.clone());
                rows.push(format!("{deeper}<key>{}</key>", escaped(key)));
                rows.push(plist_value(item, &deeper, at)?);
                at.pop();
            }
            format!("{indent}<dict>\n{}\n{indent}</dict>", rows.join("\n"))
        }
    })
}

fn plist(value: &Value) -> Result<String, Vec<String>> {
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n{}\n</plist>\n",
        plist_value(value, "", &mut Vec::new())?
    ))
}

/// A device configuration profile that sets `document` as the app's policy.
pub(super) fn profile(document: &Value) -> Result<String, String> {
    let (profile, payload) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let organization = document["organization"].as_str().unwrap_or("").trim();
    let mut content = json!({
        "PayloadDisplayName": "Perihelion policy",
        "PayloadIdentifier": format!("{BUNDLE_ID}.policy.{payload}"),
        "PayloadType": BUNDLE_ID,
        "PayloadUUID": payload.to_string(),
        "PayloadVersion": 1,
    });
    if let (Some(content), Some(keys)) = (content.as_object_mut(), document.as_object()) {
        content.extend(keys.clone());
    }
    let whole = json!({
        "PayloadContent": [content],
        "PayloadDescription": "Configures Perihelion for every user on this Mac.",
        "PayloadDisplayName": format!("Perihelion policy for {organization}"),
        "PayloadIdentifier": format!("{BUNDLE_ID}.policy"),
        "PayloadOrganization": organization,
        "PayloadScope": "System",
        "PayloadType": "Configuration",
        "PayloadUUID": profile.to_string(),
        "PayloadVersion": 1,
    });
    plist(&whole).map_err(|mut at| {
        // Past `PayloadContent.0`, and without the `value` of a setting.
        let mut path = at.split_off(at.len().min(2));
        if path.first().is_some_and(|p| p == "settings")
            && path.last().is_some_and(|p| p == "value")
        {
            path.pop();
        }
        format!(
            "{} is null, which a configuration profile cannot hold; deploy this policy as a file.",
            path.join(".")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_holds_the_policy_and_refuses_a_null() {
        let policy = json!({"schemaVersion": 1, "organization": "A & B",
            "settings": {"terminal_shell": {"value": "x", "locked": true}}});
        let made = profile(&policy).unwrap();
        assert!(made.contains("<string>A &amp; B</string>"), "{made}");
        assert!(made.contains("<key>settings</key>"));
        assert!(made.contains(BUNDLE_ID));
        let null = json!({"schemaVersion": 1, "organization": "A",
            "settings": {"default_model_id": {"value": null, "locked": true}}});
        let refused = profile(&null).unwrap_err();
        assert!(
            refused.starts_with("settings.default_model_id is null"),
            "{refused}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn installed_preferences_are_read_as_the_policy_they_hold() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("prefs.plist");
        for preferences in [
            json!({"PayloadUUID": "x", "_manualProfile": true,
                "schemaVersion": 1, "organization": "Org"}),
            json!({"Forced": [{"mcx_preference_settings":
                {"schemaVersion": 1, "organization": "Org"}}]}),
        ] {
            std::fs::write(&path, plist(&preferences).unwrap()).unwrap();
            let mode = std::fs::Permissions::from_mode(0o644);
            std::fs::set_permissions(&path, mode).unwrap();
            let owner = std::fs::metadata(&path).unwrap().uid();
            let read = read(&path, owner).unwrap().unwrap();
            let read: Value = serde_json::from_str(&read).unwrap();
            assert_eq!(read, json!({"schemaVersion": 1, "organization": "Org"}));
        }
        assert_eq!(read(&folder.path().join("none.plist"), 0), Ok(None));
    }
}
