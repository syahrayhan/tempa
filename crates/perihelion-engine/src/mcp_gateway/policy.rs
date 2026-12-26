//! Whether rules match an agent's servers by their command, which the relay
//! would change. The sources and keys are those of T3 Code's `ClaudeStdio.ts`
//! and of the Claude Agent SDK it resolves them with.
//!
//! `Err` names a source that is there and can't be read: the careful side is to
//! leave every server its own command.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::engine::AgentChoice;

/// A rule about which servers may run, or a program that writes such rules.
const RULES: [&str; 6] = [
    "allowedMcpServers",
    "deniedMcpServers",
    "allowManagedMcpServersOnly",
    "managedMcpServers",
    "policyHelper",
    "policyHelpers",
];
const MAX_SETTINGS: u64 = 8 * 1024 * 1024;

/// Whether the agent of `choice` in `workdir` must start its servers itself.
pub(super) fn agent_starts_servers_itself(
    choice: &AgentChoice,
    workdir: &Path,
) -> Result<bool, PathBuf> {
    let var = |name: &str| {
        choice
            .launch
            .env
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| PathBuf::from(value))
            .or_else(|| std::env::var_os(name).map(PathBuf::from))
    };
    match choice.provider.as_str() {
        "claude-code" => {
            let managed = Path::new(if cfg!(target_os = "macos") {
                "/Library/Application Support/ClaudeCode"
            } else {
                "/etc/claude-code"
            });
            let config = var("CLAUDE_CONFIG_DIR")
                .or_else(|| std::env::home_dir().map(|home| home.join(".claude")));
            let Some(config) = config else {
                return Ok(true);
            };
            let mut policies = Vec::new();
            if cfg!(target_os = "macos") {
                let all = Path::new("/Library/Managed Preferences");
                policies.push(all.join("com.anthropic.claudecode.plist"));
                if let Some(user) = var("USER") {
                    policies.push(all.join(user).join("com.anthropic.claudecode.plist"));
                }
            }
            claude_rules(managed, &policies, &workdir.join(config), workdir)
        }
        "codex" => {
            for file in [
                "/etc/codex/managed_config.toml",
                "/etc/codex/requirements.toml",
            ] {
                if Path::new(file).try_exists().map_err(|_| file)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// [`agent_starts_servers_itself`] for Claude: `managed` is its directory for
/// administrators, `policies` the files of the system's own policy.
pub(super) fn claude_rules(
    managed: &Path,
    policies: &[PathBuf],
    config: &Path,
    workdir: &Path,
) -> Result<bool, PathBuf> {
    let there = |file: &Path| file.try_exists().map_err(|_| file.to_owned());
    if there(&managed.join("managed-mcp.json"))? {
        return Ok(true);
    }
    for policy in policies {
        if there(policy)? && has_rules(&plist_as_json(policy)?) {
            return Ok(true);
        }
    }
    let root = main_checkout(workdir);
    let mut files = vec![
        managed.join("managed-settings.json"),
        config.join("remote-settings.json"),
        config.join("settings.json"),
    ];
    for folder in [workdir, &root] {
        files.push(folder.join(".claude/settings.json"));
        files.push(folder.join(".claude/settings.local.json"));
    }
    let drop_ins = managed.join("managed-settings.d");
    match std::fs::read_dir(&drop_ins) {
        Ok(entries) => {
            for entry in entries {
                let path = entry.map_err(|_| drop_ins.clone())?.path();
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if name.ends_with(".json") && !name.starts_with('.') {
                    files.push(path);
                }
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(_) => return Err(drop_ins),
    }
    for file in files {
        if settings(&file)?.is_some_and(|settings| has_rules(&settings)) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_rules(settings: &Value) -> bool {
    RULES.iter().any(|key| settings.get(key).is_some())
}

/// The settings of `file`, `None` when there is none.
fn settings(file: &Path) -> Result<Option<Value>, PathBuf> {
    let unreadable = || file.to_owned();
    match std::fs::metadata(file) {
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Ok(found) if found.is_file() && found.len() <= MAX_SETTINGS => {
            let text = std::fs::read(file).map_err(|_| unreadable())?;
            serde_json::from_slice(&text)
                .map(Some)
                .map_err(|_| unreadable())
        }
        _ => Err(unreadable()),
    }
}

/// A macOS preferences file, which may be binary.
fn plist_as_json(file: &Path) -> Result<Value, PathBuf> {
    Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", "--"])
        .arg(file)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice(&out.stdout).ok())
        .ok_or_else(|| file.to_owned())
}

/// Where Claude keeps a repository's local settings: the main checkout, also
/// for a linked worktree; `folder` itself outside a repository.
fn main_checkout(folder: &Path) -> PathBuf {
    let Some(checkout) = folder.ancestors().find(|dir| dir.join(".git").exists()) else {
        return folder.to_owned();
    };
    let common = std::fs::read_to_string(checkout.join(".git"))
        .ok()
        .and_then(|pointer| {
            let git_dir = checkout.join(pointer.strip_prefix("gitdir:")?.trim());
            let common = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
            git_dir.join(common.trim()).canonicalize().ok()
        });
    match common {
        Some(common) if common.ends_with(".git") => common.parent().unwrap_or(checkout).to_owned(),
        _ => checkout.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_source_and_key_of_a_rule_is_read_and_a_broken_one_counts() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let (managed, config, work) = (at("managed"), at("config"), at("work"));
        for folder in [&managed.join("managed-settings.d"), &config, &work] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let policy = at("policy.plist");
        let read = || claude_rules(&managed, std::slice::from_ref(&policy), &config, &work);
        assert_eq!(read(), Ok(false));
        for file in [
            managed.join("managed-settings.json"),
            managed.join("managed-settings.d/10-mcp.json"),
            config.join("remote-settings.json"),
            config.join("settings.json"),
            work.join(".claude/settings.local.json"),
        ] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            for key in RULES {
                std::fs::write(&file, format!("{{\"{key}\": true}}")).unwrap();
                assert_eq!(read(), Ok(true), "{key} in {}", file.display());
            }
            std::fs::write(&file, "{ not json").unwrap();
            assert_eq!(read(), Err(file.clone()));
            std::fs::write(&file, "{\"model\": \"x\"}").unwrap();
            assert_eq!(read(), Ok(false));
            std::fs::remove_file(&file).unwrap();
        }
        std::fs::write(managed.join("managed-mcp.json"), "{}").unwrap();
        assert_eq!(read(), Ok(true));
        std::fs::remove_file(managed.join("managed-mcp.json")).unwrap();
        #[cfg(target_os = "macos")]
        {
            let plist = "<plist version=\"1.0\"><dict><key>allowManagedMcpServersOnly</key>\
                         <true/></dict></plist>";
            std::fs::write(&policy, plist).unwrap();
            assert_eq!(read(), Ok(true));
            std::fs::write(&policy, "garbage {").unwrap();
            assert_eq!(read(), Err(policy.clone()));
        }
    }

    #[test]
    fn a_linked_worktree_reads_the_main_checkouts_settings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (main, tree) = (root.join("main"), root.join("tree"));
        std::fs::create_dir_all(main.join(".git/worktrees/tree")).unwrap();
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::write(main.join(".git/worktrees/tree/commondir"), "../..\n").unwrap();
        let pointer = format!("gitdir: {}\n", main.join(".git/worktrees/tree").display());
        std::fs::write(tree.join(".git"), pointer).unwrap();
        assert_eq!(main_checkout(&tree.join("sub")), main);
    }
}
