//! `perihelion policy`, as T3 Code's `t3 policy`: what an administrator checks,
//! signs and deploys. None of it opens the database or starts the app.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use perihelion_engine::{
    AppCallError, AppCommand, ManagedPolicy, call_app, manageable_settings, policy_check,
    policy_profile, sign_policy,
};
use serde_json::Value;

/// One subcommand, with its paths made absolute.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PolicyCommand {
    Show,
    Settings,
    Check(PathBuf),
    Sign {
        file: PathBuf,
        key: PathBuf,
        url: String,
    },
    Templates {
        folder: PathBuf,
        policy: Option<PathBuf>,
    },
}

/// The command after `policy`, its plain words and flags read by `cli`. `None`:
/// it is not one.
pub(crate) fn read(
    words: &[&str],
    cwd: &Path,
    key: Option<String>,
    url: Option<String>,
    policy: Option<String>,
) -> Option<Result<PolicyCommand, String>> {
    let path = |word: &str| cwd.join(word);
    Some(Ok(match words {
        ["show"] => PolicyCommand::Show,
        ["settings"] => PolicyCommand::Settings,
        ["check", file] => PolicyCommand::Check(path(file)),
        ["sign", file] => {
            let (Some(key), Some(url)) = (key, url) else {
                return Some(Err("policy sign needs --key FILE and --url URL.".into()));
            };
            PolicyCommand::Sign {
                file: path(file),
                key: path(&key),
                url,
            }
        }
        ["templates", folder] => {
            // Joining "" would write into the current folder, which was not named.
            if folder.trim().is_empty() {
                return Some(Err("The output directory cannot be empty.".into()));
            }
            PolicyCommand::Templates {
                folder: path(folder),
                policy: policy.map(|file| path(&file)),
            }
        }
        _ => return None,
    }))
}

fn print(text: &str) {
    // A pager that closed early is no fault.
    let _ = writeln!(std::io::stdout(), "{text}");
}

/// Whether the running app loaded `installed`, which waits for a restart.
fn running_app(answer: Result<Value, AppCallError>, installed: Option<&ManagedPolicy>) -> String {
    let answer = match answer {
        Ok(answer) => answer,
        Err(AppCallError::NotRunning) => {
            return "Perihelion is not running. The installed policy applies when it opens.".into();
        }
        Err(_) => {
            return "The running app does not report which policy it loaded. Restart it to apply \
                    the installed policy."
                .into();
        }
    };
    let loaded = answer["fingerprint"].as_str();
    if loaded == installed.map(ManagedPolicy::fingerprint).as_deref() {
        return match loaded {
            Some(_) => "The running app loaded this policy.",
            None => "The running app has no policy, as installed.",
        }
        .into();
    }
    let what = match loaded {
        Some(fingerprint) => format!(
            "{}'s policy from {} (fingerprint {fingerprint})",
            answer["organization"].as_str().unwrap_or_default(),
            answer["source"].as_str().unwrap_or_default(),
        ),
        None => "no policy".to_owned(),
    };
    format!("The running app loaded {what}. Restart Perihelion to apply the installed policy.")
}

pub(crate) fn run(data_dir: &Path, command: &PolicyCommand) -> Result<i32, String> {
    match command {
        PolicyCommand::Show => {
            let installed = ManagedPolicy::installed(data_dir).map_err(|e| e.to_string())?;
            match &installed {
                Some(policy) => print(&policy.described()),
                None => {
                    print("No managed policy on this machine. Every setting belongs to the user.");
                }
            }
            let answer = call_app(data_dir, &AppCommand::Policy);
            print(&format!("\n{}", running_app(answer, installed.as_ref())));
        }
        PolicyCommand::Settings => {
            for (path, value) in manageable_settings() {
                print(&format!("{path} = {value}"));
            }
        }
        PolicyCommand::Check(file) => print(&policy_check(file)?.described()),
        PolicyCommand::Sign { file, key, url } => {
            let key = std::fs::read_to_string(key)
                .map_err(|error| format!("Can't read {}: {error}.", key.display()))?;
            print(&sign_policy(file, &key, url)?);
        }
        PolicyCommand::Templates { folder, policy } => {
            let profile = policy_profile(policy.as_deref())?;
            let file = folder.join("macos").join("perihelion.mobileconfig");
            std::fs::create_dir_all(folder.join("macos"))
                .and_then(|()| std::fs::write(&file, profile))
                .map_err(|error| format!("Can't write {}: {error}.", file.display()))?;
            print(&file.display().to_string());
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_running_app_is_told_apart_from_what_is_installed() {
        let none = running_app(Ok(json!({"fingerprint": null})), None);
        assert_eq!(none, "The running app has no policy, as installed.");
        let other = running_app(
            Ok(json!({"fingerprint": "ab", "organization": "Org", "source": "/p"})),
            None,
        );
        assert!(
            other.contains("Org's policy from /p (fingerprint ab). Restart"),
            "{other}"
        );
        assert!(running_app(Err(AppCallError::NotRunning), None).contains("is not running"));
    }
}
