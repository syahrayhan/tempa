//! `/spec`: write a spec before code, then build it one task at a time.
//! `/spec <feature>` asks the agent for the spec, `/spec` (or `/spec next`)
//! sends the next unticked task, and `/spec status` shows progress.

use perihelion_engine::{
    SpecInfo, list_specs, spec_path, spec_prompt, spec_slug, spec_task_prompt,
};

use super::*;

/// One line per spec: its name and how many tasks are done.
pub(super) fn spec_status_notice(specs: &[SpecInfo]) -> String {
    if specs.is_empty() {
        return "No specs in this chat's folder yet. Start one with /spec <feature>.".into();
    }
    let lines: Vec<String> = specs
        .iter()
        .map(|spec| match (spec.total, &spec.next) {
            (0, _) => format!("{}: no tasks yet", spec.slug),
            (_, Some(next)) => format!(
                "{}: {} of {} done, next: {next}",
                spec.slug, spec.done, spec.total
            ),
            (_, None) => format!("{}: all {} done", spec.slug, spec.total),
        })
        .collect();
    lines.join("\n")
}

/// A slug for `feature` that no spec in `workdir` uses yet.
pub(super) fn fresh_slug(workdir: &std::path::Path, feature: &str) -> String {
    let base = spec_slug(feature);
    let mut slug = base.clone();
    let mut n = 2;
    while spec_path(workdir, &slug).exists() {
        slug = format!("{base}-{n}");
        n += 1;
    }
    slug
}

impl Workspace {
    pub(super) fn run_spec(&mut self, args: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            self.notice = Some("Open a chat to write a spec in.".into());
            cx.notify();
            return;
        };
        let workdir = open.workdir.clone();
        let prompt = match args.trim() {
            "status" => {
                self.notice = Some(spec_status_notice(&list_specs(&workdir)).into());
                cx.notify();
                return;
            }
            "" | "next" => {
                let specs = list_specs(&workdir);
                match specs
                    .iter()
                    .find_map(|spec| spec.next.as_ref().map(|next| (spec, next)))
                {
                    Some((spec, next)) => spec_task_prompt(&spec.dir, next),
                    None => {
                        self.notice = Some(
                            if specs.is_empty() {
                                "No spec yet. Start one with /spec <feature>.".to_owned()
                            } else {
                                "Every spec task is ticked. Start another with /spec <feature>."
                                    .to_owned()
                            }
                            .into(),
                        );
                        cx.notify();
                        return;
                    }
                }
            }
            feature => spec_prompt(feature, &fresh_slug(&workdir, feature)),
        };
        self.composer
            .update(cx, |state, cx| state.set_value(prompt, window, cx));
        self.send(window, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lists_progress_and_slugs_stay_unique() {
        let spec = |slug: &str, done, total, next: Option<&str>| SpecInfo {
            dir: String::new(),
            slug: slug.into(),
            done,
            total,
            next: next.map(Into::into),
            modified: None,
        };
        let notice = spec_status_notice(&[
            spec("dark-mode", 1, 3, Some("2. Toggle")),
            spec("export", 2, 2, None),
            spec("empty", 0, 0, None),
        ]);
        assert!(notice.contains("dark-mode: 1 of 3 done, next: 2. Toggle"));
        assert!(notice.contains("export: all 2 done"));
        assert!(notice.contains("empty: no tasks yet"));
        assert!(spec_status_notice(&[]).contains("/spec <feature>"));

        let dir = tempfile::tempdir().unwrap();
        assert_eq!(fresh_slug(dir.path(), "Dark mode"), "dark-mode");
        std::fs::create_dir_all(spec_path(dir.path(), "dark-mode")).unwrap();
        assert_eq!(fresh_slug(dir.path(), "Dark mode"), "dark-mode-2");
    }
}
