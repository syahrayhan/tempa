//! The rows of Project defaults that override Settings and `perihelion.json`: each
//! says where its value comes from and can be reset to inherit it.

use super::project_defaults::Editor;
use super::*;
use gpui_kit::component::switch::Switch;
use perihelion_engine::{
    CleanupRules, KeepWhen, ProjectCleanup, ProjectDefaults, Source, Submodules,
};

const DAYS: [Option<u32>; 6] = [None, Some(1), Some(7), Some(14), Some(30), Some(90)];

/// One setting: what it is, where its value comes from and its choices.
struct Choice<T> {
    id: &'static str,
    title: &'static str,
    note: String,
    options: Vec<(String, T)>,
    current: T,
    /// Puts the value back to inherited; `None` when it is.
    reset: Option<fn(&mut ProjectDefaults)>,
    apply: fn(&mut ProjectDefaults, T),
}

/// What "Default merge method" says it does, here and in Settings.
pub(crate) const MERGE_METHOD_NOTE: &str =
    "Pull requests start with this method. Last selected reuses whatever you chose most recently.";

/// What switching a skill off reaches, here and in Settings.
pub(crate) const SKILLS_NOTE: &str = "Claude, Codex and OpenCode can hide a skill. \
     Other agents have no way to hide one, so they can still use it.";

/// How many skills the dialog lists before it asks: some people have hundreds.
const MANY_SKILLS: usize = 12;

/// The methods of "Default merge method" and what each is called.
pub(crate) const MERGE_METHODS: [(&str, &str); 4] = [
    ("Last selected", ""),
    ("Merge", "merge"),
    ("Squash and merge", "squash"),
    ("Rebase and merge", "rebase"),
];

fn on_off(value: bool) -> &'static str {
    if value { "On" } else { "Off" }
}

fn env_label(worktree: bool) -> &'static str {
    if worktree {
        "New worktree"
    } else {
        "Local checkout"
    }
}

fn days_label(days: Option<u32>) -> String {
    match days {
        None => "Off".into(),
        Some(1) => "1 day".into(),
        Some(n) => format!("{n} days"),
    }
}

/// The project's own rules, made from Settings' when they are first changed.
fn custom(draft: &mut ProjectDefaults, change: impl FnOnce(&mut CleanupRules)) {
    if let Some(ProjectCleanup::Custom(rules)) = &mut draft.cleanup {
        change(rules);
    }
}

fn choice<T: Clone + PartialEq + 'static>(row: Choice<T>, cx: &mut Context<Editor>) -> AnyElement {
    let Choice {
        id,
        title,
        note,
        options,
        current,
        reset,
        apply,
    } = row;
    let label = options
        .iter()
        .find(|(_, value)| *value == current)
        .map(|(label, _)| label.clone())
        .unwrap_or_default();
    let editor = cx.entity().downgrade();
    let muted = cx.theme().muted_foreground;
    v_flex()
        .gap_1()
        .child(div().text_sm().font_medium().child(title))
        .child(div().text_xs().text_color(muted).child(note))
        .child(
            h_flex()
                .gap_2()
                .child(
                    Button::new(id)
                        .outline()
                        .label(label)
                        .accessibility_label(title)
                        .icon(IconName::ChevronDown)
                        .dropdown_menu(move |menu, _, _| {
                            options.iter().fold(menu, |menu, (label, value)| {
                                let (editor, value) = (editor.clone(), value.clone());
                                menu.item(
                                    PopupMenuItem::new(label.clone())
                                        .checked(value == current)
                                        .on_click(move |_, _, cx| {
                                            let value = value.clone();
                                            let _ = editor.update(cx, |editor, cx| {
                                                apply(&mut editor.draft, value);
                                                editor.error = None;
                                                cx.notify();
                                            });
                                        }),
                                )
                            })
                        }),
                )
                .when_some(reset, |el, reset| {
                    el.child(
                        Button::new(SharedString::from(format!("{id}-reset")))
                            .ghost()
                            .label("Reset")
                            .accessibility_label(SharedString::from(format!("Reset {title}")))
                            .on_click(cx.listener(move |editor, _, _, cx| {
                                reset(&mut editor.draft);
                                cx.notify();
                            })),
                    )
                }),
        )
        .into_any_element()
}

fn switch(
    id: SharedString,
    title: SharedString,
    on: bool,
    apply: impl Fn(&mut ProjectDefaults, bool) + 'static,
    cx: &mut Context<Editor>,
) -> AnyElement {
    h_flex()
        .justify_between()
        .gap_2()
        .child(div().text_sm().child(title.clone()))
        .child(
            Switch::new(id)
                .checked(on)
                .accessibility_label(title)
                .on_click(cx.listener(move |editor, on: &bool, _, cx| {
                    apply(&mut editor.draft, *on);
                    cx.notify();
                })),
        )
        .into_any_element()
}

/// Where a row's value comes from.
fn source_note<T>(own: Option<T>, inherited: &str, source: &str) -> String {
    match own {
        Some(_) => format!("This project. Otherwise {inherited}, from {source}."),
        None => format!("From {source}."),
    }
}

impl Editor {
    pub(super) fn override_rows(
        &self,
        settings_cleanup: CleanupRules,
        agents: &[AgentChoice],
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(inherited) = self.inherited else {
            return Vec::new();
        };
        let draft = &self.draft;
        let named = |source| match source {
            Source::ProjectFile => inherited.file_name,
            other => other.label(),
        };
        let env = inherited.new_worktree;
        let from = env_label(env.value);
        let new_threads = Choice {
            id: "project-new-threads",
            title: "New threads",
            note: source_note(draft.new_worktree, from, named(env.source)),
            options: vec![
                (format!("Inherit ({from})"), None),
                (env_label(true).into(), Some(true)),
                (env_label(false).into(), Some(false)),
            ],
            current: draft.new_worktree,
            reset: draft
                .new_worktree
                .map(|_| (|d: &mut ProjectDefaults| d.new_worktree = None) as fn(&mut _)),
            apply: |d, value| d.new_worktree = value,
        };
        let remote = inherited.start_from_remote;
        let from = on_off(remote.value);
        let start_from_remote = Choice {
            id: "project-from-remote",
            title: "Start from remote",
            note: source_note(draft.start_from_remote, from, named(remote.source)),
            options: vec![
                (format!("Inherit ({from})"), None),
                ("On".into(), Some(true)),
                ("Off".into(), Some(false)),
            ],
            current: draft.start_from_remote,
            reset: draft
                .start_from_remote
                .map(|_| (|d: &mut ProjectDefaults| d.start_from_remote = None) as fn(&mut _)),
            apply: |d, value| d.start_from_remote = value,
        };
        let modules = inherited.submodules;
        let from = modules.value.label();
        let submodules = Choice {
            id: "project-submodules",
            title: "Submodules",
            note: source_note(draft.submodules, from, named(modules.source)),
            options: std::iter::once((format!("Inherit ({from})"), None))
                .chain(Submodules::ALL.map(|mode| (mode.label().to_owned(), Some(mode))))
                .collect(),
            current: draft.submodules,
            reset: draft
                .submodules
                .map(|_| (|d: &mut ProjectDefaults| d.submodules = None) as fn(&mut _)),
            apply: |d, value| d.submodules = value,
        };
        let cleanup = Choice {
            id: "project-cleanup",
            title: "Automatic worktree cleanup",
            note: match draft.cleanup {
                None => "From Settings.".into(),
                Some(_) => "This project.".into(),
            },
            options: vec![
                ("Inherit".into(), None),
                ("Off".into(), Some(ProjectCleanup::Off)),
                (
                    "Custom".into(),
                    Some(ProjectCleanup::Custom(match draft.cleanup {
                        Some(ProjectCleanup::Custom(rules)) => rules,
                        _ => settings_cleanup,
                    })),
                ),
            ],
            current: draft.cleanup,
            reset: draft
                .cleanup
                .map(|_| (|d: &mut ProjectDefaults| d.cleanup = None) as fn(&mut _)),
            apply: |d, value| d.cleanup = value,
        };
        let from = on_off(inherited.auto_pull);
        let auto_pull = Choice {
            id: "project-auto-pull",
            title: "Automatically pull",
            note: format!(
                "Keeps this project's default branch current when the checkout has no local changes or commits. {}",
                source_note(draft.auto_pull, from, Source::Settings.label())
            ),
            options: vec![
                (format!("Inherit ({from})"), None),
                ("On".into(), Some(true)),
                ("Off".into(), Some(false)),
            ],
            current: draft.auto_pull,
            reset: draft
                .auto_pull
                .map(|_| (|d: &mut ProjectDefaults| d.auto_pull = None) as fn(&mut _)),
            apply: |d, value| d.auto_pull = value,
        };
        let mut rows = vec![
            self.unless_fixed("new_worktree", "New threads", choice(new_threads, cx)),
            self.unless_fixed(
                "start_from_remote",
                "Start from remote",
                choice(start_from_remote, cx),
            ),
            self.unless_fixed("submodules", "Submodules", choice(submodules, cx)),
            self.unless_fixed("cleanup", "Automatic worktree cleanup", choice(cleanup, cx)),
        ];
        if let Some(ProjectCleanup::Custom(rules)) = draft.cleanup {
            rows.extend(cleanup_rows(rules, cx));
        }
        rows.push(self.unless_fixed("auto_pull", "Automatically pull", choice(auto_pull, cx)));
        let from = MERGE_METHODS
            .iter()
            .find(|(_, name)| *name == inherited.merge_method)
            .map_or("Last selected", |(label, _)| label);
        let merge_method = Choice {
            id: "project-merge-method",
            title: "Default merge method",
            note: format!(
                "{MERGE_METHOD_NOTE} {}",
                source_note(
                    draft.merge_method.as_deref(),
                    from,
                    Source::Settings.label()
                )
            ),
            options: std::iter::once((format!("Inherit ({from})"), None))
                .chain(MERGE_METHODS.map(|(label, name)| (label.to_owned(), Some(name.to_owned()))))
                .collect(),
            current: draft.merge_method.clone(),
            reset: draft
                .merge_method
                .as_ref()
                .map(|_| (|d: &mut ProjectDefaults| d.merge_method = None) as fn(&mut _)),
            apply: |d, value| d.merge_method = value,
        };
        rows.push(self.unless_fixed(
            "merge_method",
            "Default merge method",
            choice(merge_method, cx),
        ));

        let mut providers: Vec<(String, String)> = Vec::new();
        for agent in agents {
            if !providers.iter().any(|(id, _)| *id == agent.provider) {
                providers.push((agent.provider.clone(), provider_name(&agent.label)));
            }
        }
        rows.push(
            div()
                .text_sm()
                .font_medium()
                .child("Agents in this project")
                .into_any_element(),
        );
        for (provider, name) in providers {
            let on = !draft.disabled_providers.contains(&provider);
            rows.push(switch(
                format!("project-agent-{provider}").into(),
                name.into(),
                on,
                move |draft, on| {
                    draft.disabled_providers.retain(|id| *id != provider);
                    if !on {
                        draft.disabled_providers.push(provider.clone());
                    }
                },
                cx,
            ));
        }
        rows
    }

    /// The switches of the project's MCP servers and skills.
    pub(super) fn tool_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let draft = &self.draft;
        let mut rows = Vec::new();
        let heading =
            |text: &'static str| div().text_sm().font_medium().child(text).into_any_element();
        if !self.tools.servers.is_empty() {
            rows.push(heading("MCP servers in this project"));
        }
        for server in &self.tools.servers {
            let (name, base) = (server.name.clone(), server.enabled);
            let on = draft.mcp_enabled.get(&name).copied().unwrap_or(base);
            rows.push(switch(
                format!("project-mcp-{name}").into(),
                name.clone().into(),
                on,
                move |draft, on| {
                    draft.mcp_enabled.remove(&name);
                    if on != base {
                        draft.mcp_enabled.insert(name.clone(), on);
                    }
                },
                cx,
            ));
        }
        if !self.tools.skills.is_empty() {
            rows.push(heading("Skills in this project"));
            rows.push(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SKILLS_NOTE)
                    .into_any_element(),
            );
        }
        let count = self.tools.skills.len();
        if count > MANY_SKILLS && !self.all_skills {
            rows.push(
                Button::new("project-skills-all")
                    .outline()
                    .label(format!("Show {count} skills"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.all_skills = true;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
            return rows;
        }
        let fixed = self
            .managed
            .as_ref()
            .is_some_and(|(_, fields)| fields.contains(&"disabled_skills"));
        if fixed && !self.tools.skills.is_empty() {
            rows.push(self.unless_fixed("disabled_skills", "Skills", div()));
            return rows;
        }
        for name in &self.tools.skills {
            let name = name.clone();
            let off = self.tools.skills_off.contains(&name);
            let on = !draft.disabled_skills.get(&name).copied().unwrap_or(off);
            rows.push(switch(
                format!("project-skill-{name}").into(),
                name.clone().into(),
                on,
                move |draft, on| {
                    draft.disabled_skills.remove(&name);
                    if on == off {
                        draft.disabled_skills.insert(name.clone(), !on);
                    }
                },
                cx,
            ));
        }
        rows
    }
}

/// An account's label without the account, which is the provider's name.
fn provider_name(label: &str) -> String {
    label
        .split_once(" (")
        .map_or(label, |(name, _)| name)
        .to_owned()
}

fn cleanup_rows(rules: CleanupRules, cx: &mut Context<Editor>) -> Vec<AnyElement> {
    let days = |id, title, current, apply| Choice {
        id,
        title,
        note: "This project.".into(),
        options: DAYS.map(|days| (days_label(days), days)).to_vec(),
        current,
        reset: None,
        apply,
    };
    let inactive = days(
        "project-cleanup-inactive",
        "Delete inactive worktrees",
        rules.worktree_after_days,
        |d: &mut ProjectDefaults, days| custom(d, |r| r.worktree_after_days = days),
    );
    let mut settled = days(
        "project-cleanup-settled",
        "Delete settled worktrees",
        rules.worktree_settled_after_days,
        |d, days| custom(d, |r| r.worktree_settled_after_days = days),
    );
    settled.options.insert(1, ("0 days".into(), Some(0)));
    let keep = Choice {
        id: "project-cleanup-keep",
        title: "Keep worktrees with local changes",
        note: "Commits that are not pushed always keep a worktree.".into(),
        options: vec![
            ("Uncommitted changes".into(), KeepWhen::UncommittedChanges),
            ("Any local files".into(), KeepWhen::AnyLocalFiles),
        ],
        current: rules.keep_when,
        reset: None,
        apply: |d, keep| custom(d, |r| r.keep_when = keep),
    };
    vec![
        switch(
            "project-cleanup-deleted".into(),
            "Delete worktrees with deleted threads".into(),
            rules.worktree_on_delete,
            |d, on| custom(d, |r| r.worktree_on_delete = on),
            cx,
        ),
        switch(
            "project-cleanup-merged".into(),
            "Delete merged worktrees".into(),
            rules.worktree_on_merge,
            |d, on| custom(d, |r| r.worktree_on_merge = on),
            cx,
        ),
        switch(
            "project-cleanup-unchanged".into(),
            "Delete unchanged worktrees".into(),
            rules.worktree_unchanged,
            |d, on| custom(d, |r| r.worktree_unchanged = on),
            cx,
        ),
        choice(inactive, cx),
        choice(settled, cx),
        choice(keep, cx),
    ]
}

#[cfg(test)]
mod tests {
    /// The setting comes before the last pick, so it must not say otherwise.
    #[test]
    fn the_merge_method_note_says_what_choosing_one_does() {
        assert!(super::MERGE_METHOD_NOTE.starts_with("Pull requests start with this method."));
    }
}
