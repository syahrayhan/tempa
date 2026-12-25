//! Build-time only. Never read the user's working directory or run Git at app startup.
use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn git(root: &Path, args: &[&str]) -> Option<String> {
    // A source archive inside another checkout must not inherit the outer revision.
    if !root.join(".git").exists() {
        return None;
    }
    let output = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|value| value.trim_end().to_owned())
}
pub fn short_revision(full: &str) -> Option<String> {
    (matches!(full.len(), 40 | 64) && full.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| full[..12].to_ascii_lowercase())
}
pub fn metadata(root: &Path) -> (Option<String>, Vec<PathBuf>) {
    let revision =
        git(root, &["rev-parse", "--verify", "HEAD^{commit}"]).and_then(|s| short_revision(&s));
    let mut watch = Vec::new();
    if root.join(".git").is_file() {
        watch.push(root.join(".git"));
    }
    let symref = git(root, &["symbolic-ref", "--quiet", "HEAD"]);
    for name in ["HEAD", "packed-refs"].into_iter().chain(symref.as_deref()) {
        if let Some(s) = git(root, &["rev-parse", "--git-path", name]) {
            let path = root.join(s);
            if path.is_file() {
                watch.push(path);
            } else if name.starts_with("refs/")
                && let Some(parent) = path.ancestors().skip(1).find(|p| p.is_dir())
            {
                // A packed ref may become a loose ref on the next commit.
                watch.push(parent.to_owned());
            }
        }
    }
    (revision, watch)
}
// Channel is a controlled label, never an arbitrary environment value.
pub fn channel(on_actions: bool, workflow: Option<&str>, ref_type: Option<&str>) -> &'static str {
    match (on_actions, workflow, ref_type) {
        (true, Some("Release"), Some("tag")) => "Release build",
        (true, _, _) => "CI",
        _ => "Local",
    }
}
