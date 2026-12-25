use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Largest rule file kept, in bytes.
const MAX_RULE_BYTES: u64 = 32 * 1024;

/// A project rule file loaded from disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleFile {
    /// Path relative to the project root, with `/` separators.
    pub path: String,
    /// File content, cut to 32 KB.
    pub text: String,
}

/// Loads `AGENTS.md`, `CLAUDE.md` and `.perihelion/rules/*.md` from `root`, in that
/// order (the rules directory sorted by file name), then those of `.tempa/rules`, from when
/// the app was called Tempa. Missing or unreadable files are skipped, and each file is capped
/// at 32 KB.
pub fn load_rule_files(root: &Path) -> Vec<RuleFile> {
    let mut rules = Vec::new();
    for name in ["AGENTS.md", "CLAUDE.md"] {
        push_rule(&mut rules, root, name.to_owned());
    }
    for dir in [".perihelion/rules", ".tempa/rules"] {
        let Ok(entries) = fs::read_dir(root.join(dir)) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| {
                Path::new(name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            })
            .collect();
        names.sort();
        for name in names {
            push_rule(&mut rules, root, format!("{dir}/{name}"));
        }
    }
    rules
}

fn push_rule(rules: &mut Vec<RuleFile>, root: &Path, rel: String) {
    let path = root.join(&rel);
    if !path.is_file() {
        return;
    }
    match read_capped(&path) {
        Ok(text) => rules.push(RuleFile { path: rel, text }),
        Err(error) => log::warn!("skipping rule file `{rel}`: {error}"),
    }
}

fn read_capped(path: &Path) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_RULE_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(match std::str::from_utf8(&bytes) {
        Ok(text) => text.to_owned(),
        // The cap may cut a multi-byte character in half; drop the fragment.
        Err(error) if error.error_len().is_none() => {
            String::from_utf8_lossy(&bytes[..error.valid_up_to()]).into_owned()
        }
        Err(_) => String::from_utf8_lossy(&bytes).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_project_has_no_rules() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_rule_files(dir.path()).is_empty());
    }

    #[test]
    fn loads_files_in_documented_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("CLAUDE.md"), "claude").unwrap();
        fs::write(root.join("AGENTS.md"), "agents").unwrap();
        fs::create_dir_all(root.join(".perihelion/rules")).unwrap();
        fs::write(root.join(".perihelion/rules/b.md"), "b").unwrap();
        fs::write(root.join(".perihelion/rules/a.md"), "a").unwrap();
        fs::write(root.join(".perihelion/rules/notes.txt"), "ignored").unwrap();
        fs::create_dir_all(root.join(".perihelion/rules/dir.md")).unwrap();
        fs::create_dir_all(root.join(".tempa/rules")).unwrap();
        fs::write(root.join(".tempa/rules/a.md"), "old").unwrap();

        let rules = load_rule_files(root);
        let summary: Vec<(&str, &str)> = rules
            .iter()
            .map(|r| (r.path.as_str(), r.text.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("AGENTS.md", "agents"),
                ("CLAUDE.md", "claude"),
                (".perihelion/rules/a.md", "a"),
                (".perihelion/rules/b.md", "b"),
                (".tempa/rules/a.md", "old"),
            ]
        );
    }

    #[test]
    fn rule_files_are_capped_at_32_kb() {
        let dir = tempfile::tempdir().unwrap();
        // Multi-byte characters so the cap lands inside one.
        fs::write(dir.path().join("AGENTS.md"), "é".repeat(40_000)).unwrap();
        let rules = load_rule_files(dir.path());
        assert_eq!(rules.len(), 1);
        assert!(rules[0].text.len() <= 32 * 1024);
        assert!(rules[0].text.len() > 32 * 1024 - 4);
        assert!(rules[0].text.chars().all(|c| c == 'é'));
    }
}
