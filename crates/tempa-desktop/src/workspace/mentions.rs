//! `@` in the composer: suggests the checkout's files and turns the pick
//! into a mention, and pasted pictures or files become attachments.

use super::*;

/// Most files kept from one listing; keeps a huge repository responsive.
const MAX_LISTED: usize = 20_000;

/// The `@` word being typed at the end of `text`: its byte offset and what
/// follows the `@`. `None` unless the `@` starts a word (so an email address
/// doesn't count) and nothing after it is blank or quoted.
pub(super) fn mention_query(text: &str) -> Option<(usize, &str)> {
    let at = text.rfind('@')?;
    let starts_word = text[..at]
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || c == '(');
    let query = &text[at + 1..];
    // `@table.rs:26` names its line already; there is nothing left to look for.
    let names_a_line = query
        .split_once(':')
        .is_some_and(|(_, line)| line.starts_with(|c: char| c.is_ascii_digit()));
    (starts_word && !names_a_line && !query.contains(char::is_whitespace) && !query.contains('"'))
        .then_some((at, query))
}

/// The files that best match `query`, best first: a match in the file name
/// beats one elsewhere in the path, which beats the letters in order, and a
/// shorter path wins a tie. An empty query lists the shortest paths.
pub(crate) fn rank_paths(paths: &[String], query: &str, limit: usize) -> Vec<String> {
    let needle = query.to_lowercase();
    ranked(paths, limit, |lower| {
        path_tier(&needle, lower).map(u32::from)
    })
}

/// [`rank_paths`] for "Go to file", as T3 Code matches it: every word must match,
/// each on its own.
pub(crate) fn rank_paths_by_words(paths: &[String], query: &str, limit: usize) -> Vec<String> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    ranked(paths, limit, |lower| {
        words
            .iter()
            .map(|word| path_tier(word, lower).map(u32::from))
            .sum()
    })
}

/// How a lowercased `needle` matches a lowercased path; less is better.
fn path_tier(needle: &str, lower: &str) -> Option<u8> {
    let name_start = lower
        .trim_end_matches('/')
        .rfind('/')
        .map_or(0, |slash| slash + 1);
    if needle.is_empty() {
        Some(0)
    } else if let Some(at) = lower[name_start..].find(needle) {
        Some(u8::from(at != 0))
    } else if lower.contains(needle) {
        Some(2)
    } else {
        is_subsequence(needle, lower).then_some(3)
    }
}

fn ranked(paths: &[String], limit: usize, score: impl Fn(&str) -> Option<u32>) -> Vec<String> {
    let mut scored: Vec<(u32, usize, &String)> = paths
        .iter()
        .filter_map(|path| Some((score(&path.to_lowercase())?, path.len(), path)))
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(b.2)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, path)| path.clone())
        .collect()
}

pub(super) fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut letters = haystack.chars();
    needle.chars().all(|c| letters.any(|h| h == c))
}

/// The checkout's files as git sees them, tracked plus untracked ones that
/// aren't ignored, then their folders, each with a `/` at the end. Empty
/// outside a git checkout.
pub(super) fn list_project_files(workdir: &std::path::Path) -> Vec<String> {
    let output = std::process::Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(workdir)
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let mut files: Vec<String> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect();
    files.sort();
    files.dedup();
    files.truncate(MAX_LISTED);
    let folders: std::collections::BTreeSet<String> = files
        .iter()
        .flat_map(|file| {
            file.match_indices('/')
                .map(|(slash, _)| file[..=slash].into())
        })
        .collect();
    // Git lists a checkout nested in this one as a folder already.
    files.retain(|file| !folders.contains(file));
    files.extend(folders);
    files
}

/// Where a pasted picture is written: outside the checkout, so the agent
/// never commits it, with a name that won't clash.
pub(super) fn pasted_image_path(dir: &std::path::Path, stamp: i64, n: usize, ext: &str) -> PathBuf {
    dir.join(format!("pasted-{stamp}-{n}.{ext}"))
}

impl Workspace {
    /// Starts listing the open checkout's files for `@` suggestions, once
    /// per checkout unless asked to list `again`.
    pub(super) fn load_mention_files(&mut self, again: bool, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let workdir = open.workdir.clone();
        let fresh = self
            .mention_files
            .as_ref()
            .is_some_and(|(dir, _)| *dir == workdir);
        if (fresh && !again) || self.mention_loading.as_ref() == Some(&workdir) {
            return;
        }
        self.mention_loading = Some(workdir.clone());
        cx.spawn(async move |this, cx| {
            let files = cx
                .background_spawn({
                    let workdir = workdir.clone();
                    async move { list_project_files(&workdir) }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.mention_loading.as_ref() == Some(&workdir) {
                    this.mention_loading = None;
                }
                this.mention_files = Some((workdir, Rc::new(files)));
                cx.notify();
            });
        })
        .detach();
    }

    /// Takes pictures and copied files from a paste as attachments. Returns
    /// whether the paste held any, so plain text still goes in as typed.
    pub(super) fn paste_attachments(
        &mut self,
        images: Vec<(&'static str, Vec<u8>)>,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(open) = &self.open else { return false };
        if images.is_empty() && paths.is_empty() {
            return false;
        }
        let workdir = open.workdir.clone();
        for path in paths {
            composer_attachments::add_attachment(
                &mut self.attached_files,
                &mut self.attachment_origins,
                &path,
                &workdir,
                false,
            );
        }
        if !images.is_empty() {
            let dir = crate::attachment_preview::pasted_root();
            if let Err(error) = std::fs::create_dir_all(&dir) {
                self.fail("Couldn't keep the pasted picture", error);
                cx.notify();
                return true;
            }
            let stamp = now_ms();
            for (n, (ext, bytes)) in images.into_iter().enumerate() {
                let path = pasted_image_path(&dir, stamp, n, ext);
                use std::io::Write as _;
                let result =
                    std::fs::File::create_new(&path).and_then(|mut file| file.write_all(&bytes));
                match result {
                    Ok(()) => composer_attachments::add_attachment(
                        &mut self.attached_files,
                        &mut self.attachment_origins,
                        &path,
                        &workdir,
                        true,
                    ),
                    Err(error) => self.fail("Couldn't keep the pasted picture", error),
                }
            }
        }
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mention_word_starts_a_word_and_runs_to_the_end() {
        assert_eq!(mention_query("@"), Some((0, "")));
        assert_eq!(mention_query("look at @src/ma"), Some((8, "src/ma")));
        assert_eq!(mention_query("mail me@home.com"), None);
        assert_eq!(mention_query("@src/main.rs done"), None);
        assert_eq!(mention_query("@\"my docs"), None);
        assert_eq!(mention_query("no mention"), None);
    }

    #[test]
    fn file_names_beat_paths_and_letters_in_order() {
        let paths: Vec<String> = [
            "README.md",
            "crates/app/src/main.rs",
            "src/domain/main_window.rs",
            "docs/maintaining.md",
            "src/m/a/i/n.txt",
            "Cargo.toml",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            rank_paths(&paths, "main", 10),
            [
                "docs/maintaining.md",
                "crates/app/src/main.rs",
                "src/domain/main_window.rs",
                "src/m/a/i/n.txt",
            ]
        );
        assert_eq!(rank_paths(&paths, "MAIN.rs", 1), ["crates/app/src/main.rs"]);
        assert_eq!(rank_paths(&paths, "zzz", 10), Vec::<String>::new());
        assert_eq!(rank_paths(&paths, "", 2), ["README.md", "Cargo.toml"]);
    }

    #[test]
    fn listing_skips_ignored_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("target/out.bin"), "x").unwrap();
        std::fs::create_dir_all(root.join("src/ui")).unwrap();
        std::fs::write(root.join("src/ui/lib.rs"), "x").unwrap();
        assert_eq!(
            list_project_files(root),
            [".gitignore", "src/ui/lib.rs", "src/", "src/ui/"]
        );
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("a.txt"), "x").unwrap();
        git(&["init", "-q", "nested"]);
        let listed = list_project_files(root);
        assert_eq!(listed.iter().filter(|path| *path == "nested/").count(), 1);
        assert!(list_project_files(&root.join("missing")).is_empty());
    }

    #[test]
    fn pasted_pictures_get_their_own_names() {
        let dir = std::path::Path::new("/tmp/x");
        assert_eq!(
            pasted_image_path(dir, 5, 1, "png"),
            PathBuf::from("/tmp/x/pasted-5-1.png")
        );
    }
}
