//! Spec mode: before code, the agent writes a small spec (requirements with
//! acceptance criteria, a design, and a checklist of tasks) under
//! `.perihelion/specs/<slug>/`, then works through the tasks one at a time, ticking
//! each off in `tasks.md`. The files live in the repository, so the spec can be
//! reviewed in the diff, edited by hand and committed with the work.

use std::path::{Path, PathBuf};

/// Where specs live, relative to the work directory.
pub const SPEC_DIR: &str = ".perihelion/specs";
/// Where they lived when the app was called Tempa; those there are worked on in place.
const OLD_SPEC_DIR: &str = ".tempa/specs";

/// One spec found in a work directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpecInfo {
    pub slug: String,
    /// Its folder, relative to the work directory.
    pub dir: String,
    /// Ticked tasks.
    pub done: usize,
    /// All tasks.
    pub total: usize,
    /// The first unticked task, if any.
    pub next: Option<String>,
    /// When `tasks.md` last changed, for picking the spec being worked on.
    pub modified: Option<std::time::SystemTime>,
}

impl SpecInfo {
    pub fn is_finished(&self) -> bool {
        self.total > 0 && self.done == self.total
    }
}

/// A short, file-safe name for a feature description.
pub fn spec_slug(feature: &str) -> String {
    let mut slug = String::new();
    for word in feature
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(6)
    {
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&word.to_lowercase());
    }
    let slug: String = slug.chars().take(48).collect();
    let slug = slug.trim_end_matches('-').to_owned();
    if slug.is_empty() { "spec".into() } else { slug }
}

/// The folder of the spec `slug` inside `workdir`.
pub fn spec_path(workdir: &Path, slug: &str) -> PathBuf {
    workdir.join(SPEC_DIR).join(slug)
}

/// The prompt that asks the agent to write the spec for `feature`.
pub fn spec_prompt(feature: &str, slug: &str) -> String {
    let dir = format!("{SPEC_DIR}/{slug}");
    format!(
        "Write a spec for this feature before changing any code:\n\n{feature}\n\n\
         Read the code you need to understand first. Then create three files in `{dir}/`:\n\
         1. `requirements.md`: the goal in two or three sentences, then numbered user stories, \
         each with acceptance criteria written as \"WHEN <situation> THE SYSTEM SHALL <behaviour>\".\n\
         2. `design.md`: the approach, the files and types you will change or add, data flow, \
         error handling and how it will be tested.\n\
         3. `tasks.md`: a checklist of small tasks in build order, one per line as \
         `- [ ] N. <task> (requirements: 1.2, 2.1)`. Each task should be doable and testable on its own.\n\n\
         Do not change any other file yet. When the three files are written, stop and summarise \
         the plan and any open questions, so I can review or edit the spec. \
         I will then run the tasks one at a time."
    )
}

/// The prompt that asks the agent to do the next task of the spec in `dir`.
pub fn spec_task_prompt(dir: &str, task: &str) -> String {
    format!(
        "Work on the next task of the spec in `{dir}/`:\n\n{task}\n\n\
         Re-read `{dir}/requirements.md` and `{dir}/design.md` first. Do only this task, \
         with tests where they make sense, and run the project's tests or checks that cover it. \
         When it works, tick the task in `{dir}/tasks.md` by changing its `- [ ]` to `- [x]`, \
         and stop with a short summary. If the design turns out to be wrong, update `design.md` \
         and say so instead of working around it."
    )
}

/// Counts tasks in `tasks.md` text and finds the first unticked one.
pub fn parse_tasks(text: &str) -> (usize, usize, Option<String>) {
    let mut done = 0;
    let mut total = 0;
    let mut next = None;
    for line in text.lines() {
        let line = line.trim_start();
        let rest = line.strip_prefix("- ").or_else(|| line.strip_prefix("* "));
        let Some(rest) = rest else { continue };
        if let Some(task) = rest.strip_prefix("[ ]") {
            total += 1;
            if next.is_none() {
                next = Some(task.trim().to_owned());
            }
        } else if rest.starts_with("[x]") || rest.starts_with("[X]") {
            total += 1;
            done += 1;
        }
    }
    (done, total, next)
}

/// The specs in `workdir`, the most recently changed first.
pub fn list_specs(workdir: &Path) -> Vec<SpecInfo> {
    let in_dir = |dir| {
        let entries = std::fs::read_dir(workdir.join(dir)).into_iter().flatten();
        entries.flatten().map(move |entry| (dir, entry))
    };
    let mut specs: Vec<SpecInfo> = in_dir(SPEC_DIR)
        .chain(in_dir(OLD_SPEC_DIR))
        .filter(|(_, entry)| entry.path().is_dir())
        .map(|(dir, entry)| {
            let tasks = entry.path().join("tasks.md");
            let text = std::fs::read_to_string(&tasks).unwrap_or_default();
            let (done, total, next) = parse_tasks(&text);
            let slug = entry.file_name().to_string_lossy().into_owned();
            SpecInfo {
                dir: format!("{dir}/{slug}"),
                slug,
                done,
                total,
                next,
                modified: std::fs::metadata(&tasks).and_then(|m| m.modified()).ok(),
            }
        })
        .collect();
    specs.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.slug.cmp(&b.slug))
    });
    specs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_are_short_and_safe() {
        assert_eq!(
            spec_slug("Add dark mode to the settings page, please now"),
            "add-dark-mode-to-the-settings"
        );
        assert_eq!(spec_slug("  ../../etc  "), "etc");
        assert_eq!(spec_slug("!!!"), "spec");
    }

    #[test]
    fn tasks_are_counted_and_the_next_one_found() {
        let text = "# Tasks\n- [x] 1. Model\n- [ ] 2. Store (requirements: 1.1)\n  - [ ] 2.1 Migration\n* [X] 3. Done too\nnot a task [ ]\n";
        let (done, total, next) = parse_tasks(text);
        assert_eq!((done, total), (2, 4));
        assert_eq!(next.as_deref(), Some("2. Store (requirements: 1.1)"));
        assert_eq!(parse_tasks(""), (0, 0, None));
    }

    #[test]
    fn specs_are_listed_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        assert!(list_specs(dir.path()).is_empty());
        let old = spec_path(dir.path(), "old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("tasks.md"), "- [x] a\n").unwrap();
        let new = spec_path(dir.path(), "new");
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("tasks.md"), "- [x] a\n- [ ] b\n").unwrap();
        // Set the times outright; a short sleep can fall inside one tick of a
        // coarse file system clock.
        let now = std::time::SystemTime::now();
        let touch = |path: std::path::PathBuf, at| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(at)
                .unwrap();
        };
        touch(
            old.join("tasks.md"),
            now - std::time::Duration::from_secs(60),
        );
        touch(new.join("tasks.md"), now);
        let specs = list_specs(dir.path());
        assert_eq!(specs[0].slug, "new");
        assert_eq!(specs[0].next.as_deref(), Some("b"));
        assert!(specs[1].is_finished());
        // One from when the app was called Tempa is worked on where it is.
        let older = dir.path().join(OLD_SPEC_DIR).join("older");
        std::fs::create_dir_all(&older).unwrap();
        std::fs::write(older.join("tasks.md"), "- [ ] c").unwrap();
        let specs = list_specs(dir.path());
        assert_eq!(specs.len(), 3);
        assert!(specs.iter().any(|spec| spec.dir == ".tempa/specs/older"));
    }

    #[test]
    fn prompts_name_the_spec_folder() {
        assert!(spec_prompt("x", "my-spec").contains(".perihelion/specs/my-spec/"));
        let prompt = spec_task_prompt(".perihelion/specs/my-spec", "2. Store");
        assert!(
            prompt.contains("- [x]") && prompt.contains("`.perihelion/specs/my-spec/tasks.md`")
        );
    }
}
