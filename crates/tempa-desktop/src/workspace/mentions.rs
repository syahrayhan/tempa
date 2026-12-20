//! `@` in the composer: suggests the checkout's files and turns the pick
//! into a mention, and pasted pictures or files become attachments.

use super::*;

/// Most files kept from one listing; keeps a huge repository responsive.
const MAX_LISTED: usize = 20_000;
/// Rows the suggestion menu shows.
pub(super) const MENTION_ROWS: usize = 8;

/// The `@` word being typed at the end of `text`: its byte offset and what
/// follows the `@`. `None` unless the `@` starts a word (so an email address
/// doesn't count) and nothing after it is blank or quoted.
pub(super) fn mention_query(text: &str) -> Option<(usize, &str)> {
    let at = text.rfind('@')?;
    let starts_word = text[..at]
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace);
    let query = &text[at + 1..];
    (starts_word && !query.contains(char::is_whitespace) && !query.contains('"'))
        .then_some((at, query))
}

/// The files that best match `query`, best first: a match in the file name
/// beats one elsewhere in the path, which beats the letters in order, and a
/// shorter path wins a tie. An empty query lists the shortest paths.
pub(super) fn rank_paths(paths: &[String], query: &str, limit: usize) -> Vec<String> {
    let needle = query.to_lowercase();
    let mut scored: Vec<(u8, usize, &String)> = paths
        .iter()
        .filter_map(|path| {
            let lower = path.to_lowercase();
            let name_start = lower.rfind('/').map_or(0, |slash| slash + 1);
            let tier = if needle.is_empty() {
                0
            } else if let Some(at) = lower[name_start..].find(&needle) {
                if at == 0 { 0 } else { 1 }
            } else if lower.contains(&needle) {
                2
            } else if is_subsequence(&needle, &lower) {
                3
            } else {
                return None;
            };
            Some((tier, path.len(), path))
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(b.2)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, path)| path.clone())
        .collect()
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut letters = haystack.chars();
    needle.chars().all(|c| letters.any(|h| h == c))
}

/// The checkout's files as git sees them: tracked plus untracked ones that
/// aren't ignored. Empty outside a git checkout.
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
    files
}

/// Where a pasted picture is written: outside the checkout, so the agent
/// never commits it, with a name that won't clash.
pub(super) fn pasted_image_path(dir: &std::path::Path, stamp: i64, n: usize, ext: &str) -> PathBuf {
    dir.join(format!("pasted-{stamp}-{n}.{ext}"))
}

impl Workspace {
    /// Starts listing the open checkout's files for `@` suggestions, once
    /// per checkout.
    pub(super) fn load_mention_files(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let workdir = open.workdir.clone();
        let fresh = self
            .mention_files
            .as_ref()
            .is_some_and(|(dir, _)| *dir == workdir);
        if fresh || self.mention_loading.as_ref() == Some(&workdir) {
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

    /// The files the `@` word at the end of the composer matches, when one
    /// is being typed.
    pub(super) fn mention_matches(&self, cx: &App) -> Option<Vec<String>> {
        let open = self.open.as_ref()?;
        let (dir, files) = self.mention_files.as_ref()?;
        if *dir != open.workdir {
            return None;
        }
        let text = self.composer.read(cx).value();
        let (_, query) = mention_query(text.as_ref())?;
        let matches = rank_paths(files, query, MENTION_ROWS);
        (!matches.is_empty()).then_some(matches)
    }

    /// Replaces the `@` word being typed with a mention of `path`.
    pub(super) fn accept_mention(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.composer.read(cx).value().to_string();
        let Some((at, _)) = mention_query(&text) else {
            return;
        };
        let value = format!("{}{} ", &text[..at], mention_ref(path));
        self.composer.update(cx, |state, cx| {
            state.set_value(value, window, cx);
            state.focus(window, cx);
        });
        self.schedule_composer_draft_save(cx);
        cx.notify();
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
        std::fs::write(root.join("lib.rs"), "x").unwrap();
        assert_eq!(list_project_files(root), [".gitignore", "lib.rs"]);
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
