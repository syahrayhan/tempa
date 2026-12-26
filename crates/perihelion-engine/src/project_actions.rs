//! Project actions, T3 Code's `scripts`: named commands a project runs from a
//! chat, on a new worktree, or when a chat settles.

use std::collections::BTreeSet;
use std::path::Path;

use perihelion_core::{ProjectId, Thread, ThreadId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::Engine;
use crate::error::Result;
use crate::settings::RuntimeMode;
use crate::worktree_setup::ProjectConfig;

/// The most actions one list holds, as in T3 Code.
pub const MAX_ACTIONS: usize = 50;
/// The longest id, which is what a shortcut can name.
pub const MAX_ACTION_ID: usize = 24;
/// The `script.<id>.run` commands Perihelion has for `perihelion.json`.
const TAKEN_IDS: [&str; 3] = ["check", "run", "setup"];
/// The chats already known as settled, so each settling is acted on once.
const SETTLED_KEY: &str = "settled_handled";

/// Whether a new worktree still has its action to run ("due"), or gets none of
/// those that run by themselves ("held"). By folder: every chat there is bound.
fn worktree_key(path: &str) -> String {
    format!("worktree_actions:{path}")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionIcon {
    #[default]
    Play,
    Test,
    Lint,
    Configure,
    Build,
    Debug,
}

impl ActionIcon {
    pub const ALL: [Self; 6] = [
        Self::Play,
        Self::Test,
        Self::Lint,
        Self::Configure,
        Self::Build,
        Self::Debug,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Play => "Play",
            Self::Test => "Test",
            Self::Lint => "Lint",
            Self::Configure => "Configure",
            Self::Build => "Build",
            Self::Debug => "Debug",
        }
    }
}

/// One action. The fields are T3 Code's, so a list in `perihelion.json` reads as
/// it does in `t3.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProjectAction {
    /// What a shortcut names it by; empty in the file.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    pub command: String,
    pub icon: ActionIcon,
    pub run_on_worktree_create: bool,
    /// With `false` the agent waits for a new worktree's run of it.
    #[serde(rename = "async")]
    pub run_async: bool,
    pub run_on_settle: bool,
    pub stop_on_settle: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
    pub auto_open_preview: bool,
}

impl Default for ProjectAction {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            command: String::new(),
            icon: ActionIcon::default(),
            run_on_worktree_create: false,
            run_async: true,
            run_on_settle: false,
            stop_on_settle: false,
            preview_url: None,
            auto_open_preview: false,
        }
    }
}

impl ProjectAction {
    /// The command of `keybindings.json` that runs it.
    pub fn command_name(&self) -> String {
        format!("script.{}.run", self.id)
    }

    /// The action with its texts trimmed; an error names what is missing.
    pub fn checked(mut self) -> Result<Self, &'static str> {
        self.name = self.name.trim().to_owned();
        self.command = self.command.trim().to_owned();
        self.preview_url = self
            .preview_url
            .map(|url| url.trim().to_owned())
            .filter(|url| !url.is_empty());
        self.auto_open_preview &= self.preview_url.is_some();
        if self.name.is_empty() {
            return Err("Name is required.");
        }
        if self.command.is_empty() {
            return Err("Command is required.");
        }
        Ok(self)
    }
}

/// The id of a `script.<id>.run` command; `None` for any other command.
pub fn action_of_command(command: &str) -> Option<&str> {
    let id = command.strip_prefix("script.")?.strip_suffix(".run")?;
    let wanted = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    let id_like =
        (1..=MAX_ACTION_ID).contains(&id.len()) && !id.starts_with('-') && id.chars().all(wanted);
    (id_like && !TAKEN_IDS.contains(&id)).then_some(id)
}

/// An id for an action called `name` that none of `taken` has, as T3 Code makes it.
pub(crate) fn next_action_id(name: &str, taken: &[String]) -> String {
    let words: Vec<_> = name
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    let mut base = words.join("-");
    base.truncate(MAX_ACTION_ID);
    let base = base.trim_end_matches('-');
    let base = if base.is_empty() { "script" } else { base };
    let free =
        |id: &str| !TAKEN_IDS.contains(&id) && !taken.iter().any(|other| other.as_str() == id);
    if free(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| {
            let suffix = format!("-{n}");
            let keep = base.len().min(MAX_ACTION_ID - suffix.len());
            format!("{}{suffix}", &base[..keep])
        })
        .find(|id| free(id))
        .unwrap_or_else(|| base.to_owned())
}

/// Puts `action` into `list`, in the place of the one with its id. Only one
/// action runs on a new worktree and only one on settle: it takes those from
/// the others, as T3 Code does.
///
/// # Errors
/// When a name or command is missing, or the list is full.
pub fn put_action(
    list: &mut Vec<ProjectAction>,
    action: ProjectAction,
) -> std::result::Result<(), &'static str> {
    let action = action.checked()?;
    let at = list.iter().position(|other| other.id == action.id);
    if at.is_none() && list.len() >= MAX_ACTIONS {
        return Err("A project has at most 50 actions.");
    }
    for other in list.iter_mut() {
        other.run_on_worktree_create &= !action.run_on_worktree_create;
        other.run_on_settle &= !action.run_on_settle;
    }
    match at {
        Some(at) => list[at] = action,
        None => list.push(action),
    }
    Ok(())
}

/// Those of the file's actions that `list` has neither by command nor by name.
pub fn importable(file: Vec<ProjectAction>, list: &[ProjectAction]) -> Vec<ProjectAction> {
    let has = |action: &ProjectAction| {
        list.iter()
            .any(|own| own.command == action.command || own.name.eq_ignore_ascii_case(&action.name))
    };
    file.into_iter().filter(|action| !has(action)).collect()
}

impl Engine {
    /// The actions of `project`: its own list, else the one of all projects.
    ///
    /// # Errors
    /// When the settings cannot be read.
    pub fn project_actions(&self, project: &ProjectId) -> Result<Vec<ProjectAction>> {
        Ok(match self.project_defaults(project)?.actions {
            Some(own) => own,
            None => self.settings()?.project_actions,
        })
    }

    /// An id for a new action called `name`. A shortcut names an action by
    /// its id alone, so no list has it yet.
    ///
    /// # Errors
    /// When the settings cannot be read.
    pub fn new_action_id(&self, name: &str) -> Result<String> {
        Ok(next_action_id(name, &self.action_ids()?))
    }

    /// The ids of every list, this computer's projects included.
    ///
    /// # Errors
    /// When the settings cannot be read.
    pub fn action_ids(&self) -> Result<Vec<String>> {
        let mut all = self.settings()?.project_actions;
        for project in self.projects()? {
            all.extend(
                self.project_defaults(&project.id)?
                    .actions
                    .unwrap_or_default(),
            );
        }
        Ok(all.into_iter().map(|action| action.id).collect())
    }

    /// Notes a worktree made at `path`. `held` when an agent asked for it below
    /// Full access: no action runs there by itself.
    pub(crate) fn note_new_worktree(&self, path: &str, held: bool) -> Result<()> {
        let mark = if held { "held" } else { "due" };
        Ok(self.store().set_setting(&worktree_key(path), mark)?)
    }

    /// Holds the actions of the worktree of `thread`, asked for by an agent,
    /// unless the chat `asker` is in Full access.
    pub(crate) fn hold_agent_worktree(
        &self,
        thread: &Thread,
        asker: Option<&ThreadId>,
    ) -> Result<()> {
        match &thread.worktree_path {
            Some(path) if self.caller_runtime_mode(asker) != RuntimeMode::FullAccess => {
                self.note_new_worktree(path, true)
            }
            _ => Ok(()),
        }
    }

    /// The action to run on the chat's new worktree, told once.
    ///
    /// # Errors
    /// When the chat or the settings cannot be read.
    pub fn take_worktree_action(&self, thread: &ThreadId) -> Result<Option<ProjectAction>> {
        let thread = self.thread_of(thread)?;
        let Some(key) = thread.worktree_path.as_deref().map(worktree_key) else {
            return Ok(None);
        };
        if self.store().get_setting(&key)?.as_deref() != Some("due") {
            return Ok(None);
        }
        self.store().delete_setting(&key)?;
        let mut actions = self.project_actions(&thread.project_id)?.into_iter();
        Ok(actions.find(|action| action.run_on_worktree_create))
    }

    /// The action to run when `thread` settles: only in a worktree of its own,
    /// never one an agent asked for below Full access.
    ///
    /// # Errors
    /// When the settings cannot be read.
    pub fn settle_action(&self, thread: &Thread) -> Result<Option<ProjectAction>> {
        let Some(path) = &thread.worktree_path else {
            return Ok(None);
        };
        let held = self.store().get_setting(&worktree_key(path))?;
        if held.as_deref() == Some("held") {
            return Ok(None);
        }
        let mut actions = self.project_actions(&thread.project_id)?.into_iter();
        Ok(actions.find(|action| action.run_on_settle))
    }

    /// Those of `chats` (each with whether it is settled) that settled since
    /// the last call, each told once, whichever window asks. The first call
    /// ever only notes them.
    // shortcut: a deleted chat's id stays in the list; prune it if it grows.
    ///
    /// # Errors
    /// When the settings cannot be read or written.
    pub fn newly_settled(&self, chats: &[(ThreadId, bool)]) -> Result<Vec<ThreadId>> {
        let saved = self.store().get_setting(SETTLED_KEY)?;
        let mut known: BTreeSet<String> = match &saved {
            Some(text) => serde_json::from_str(text).unwrap_or_default(),
            None => BTreeSet::new(),
        };
        let mut new = Vec::new();
        for (id, settled) in chats {
            if !*settled {
                known.remove(id.as_str());
            } else if known.insert(id.as_str().to_owned()) && saved.is_some() {
                new.push(id.clone());
            }
        }
        let text = serde_json::to_string(&known).unwrap_or_default();
        if saved.as_deref() != Some(text.as_str()) {
            self.store().set_setting(SETTLED_KEY, &text)?;
        }
        Ok(new)
    }

    /// The actions the `perihelion.json` of `project` lists, and the entries
    /// left out. None of them runs before the user imports it.
    ///
    /// # Errors
    /// When the file cannot be read.
    pub fn file_actions(&self, project: &ProjectId) -> Result<(Vec<ProjectAction>, Vec<String>)> {
        let root = self.project_of(project)?.root_path;
        let scripts = ProjectConfig::load(Path::new(&root))?.scripts;
        Ok((scripts.actions, scripts.problems))
    }
}

/// The actions of a list in the repository's file, and why each entry left out
/// was.
pub(crate) fn read_actions(list: Vec<Value>) -> (Vec<ProjectAction>, Vec<String>) {
    let mut actions = Vec::new();
    let mut problems = Vec::new();
    let over = list.len().saturating_sub(MAX_ACTIONS);
    for (ix, entry) in list.into_iter().take(MAX_ACTIONS).enumerate() {
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map_or_else(
                || format!("Action {}", ix + 1),
                |name| format!("\"{name}\""),
            );
        let read = serde_json::from_value::<ProjectAction>(entry)
            .map_err(|error| error.to_string())
            .and_then(|action| action.checked().map_err(str::to_owned));
        match read {
            // An id is Perihelion's to give.
            Ok(action) => actions.push(ProjectAction {
                id: String::new(),
                ..action
            }),
            Err(why) => problems.push(format!("{name} is left out: {why}")),
        }
    }
    if over > 0 {
        problems.push(format!(
            "Only the first {MAX_ACTIONS} actions count; {over} are left out."
        ));
    }
    (actions, problems)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::Isolation;

    #[test]
    fn a_wrong_entry_is_left_out_alone_and_named() {
        let list = serde_json::json!([
            {"id": "mine", "name": " Dev ", "command": "npm run dev", "previewUrl": "http://x"},
            {"name": "Bad icon", "command": "true", "icon": "rocket"},
            {"command": "true"},
            "text",
            {"name": "Setup", "command": "npm i", "runOnWorktreeCreate": true, "async": false,
             "autoOpenPreview": true, "unknown": 1},
        ]);
        let (actions, problems) = read_actions(list.as_array().unwrap().clone());
        assert_eq!(
            actions,
            [
                ProjectAction {
                    name: "Dev".into(),
                    command: "npm run dev".into(),
                    preview_url: Some("http://x".into()),
                    ..Default::default()
                },
                // No address: nothing to open.
                ProjectAction {
                    name: "Setup".into(),
                    command: "npm i".into(),
                    run_on_worktree_create: true,
                    run_async: false,
                    ..Default::default()
                },
            ]
        );
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].starts_with("\"Bad icon\" is left out:"));
        assert_eq!(problems[1], "Action 3 is left out: Name is required.");
        assert!(problems[2].starts_with("Action 4 is left out:"));
    }

    #[test]
    fn ids_are_short_unique_and_never_those_of_the_files_scripts() {
        let taken = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        assert_eq!(next_action_id("  Dev Server! ", &[]), "dev-server");
        assert_eq!(next_action_id("Dev", &taken(&["dev", "dev-2"])), "dev-3");
        assert_eq!(next_action_id("Run", &[]), "run-2");
        assert_eq!(next_action_id("\u{1f680}", &[]), "script");
        let long = next_action_id(&"a".repeat(40), &taken(&[&"a".repeat(24)]));
        assert_eq!(long, format!("{}-2", "a".repeat(22)));
        assert_eq!(action_of_command("script.dev-2.run"), Some("dev-2"));
        for other in [
            "script.run.run",
            "script..run",
            "script.-a.run",
            "view.terminal",
        ] {
            assert_eq!(action_of_command(other), None, "{other}");
        }
    }

    #[test]
    fn saving_an_action_takes_its_roles_from_the_others() {
        let action = |id: &str, setup, settle| ProjectAction {
            id: id.into(),
            name: id.into(),
            command: "true".into(),
            run_on_worktree_create: setup,
            run_on_settle: settle,
            ..Default::default()
        };
        let mut list = vec![action("a", true, true), action("b", false, false)];
        put_action(&mut list, action("c", true, false)).unwrap();
        assert!(!list[0].run_on_worktree_create && list[0].run_on_settle);
        assert_eq!(list.len(), 3);
        put_action(&mut list, action("b", false, true)).unwrap();
        assert!(!list[0].run_on_settle && list[1].run_on_settle);
        assert_eq!(list.len(), 3);
        assert_eq!(
            put_action(&mut list, ProjectAction::default()),
            Err("Name is required.")
        );
        let file = vec![action("", false, false), action("new", false, false)];
        let mut by_command = file.clone();
        by_command[1].command = "other".into();
        assert_eq!(importable(by_command, &list).len(), 1);
        assert!(importable(file, &list).is_empty());
    }

    #[test]
    fn a_project_has_its_own_list_or_the_one_of_all_projects() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("code");
        std::fs::create_dir(&root).unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let id = engine.add_project(&root).unwrap().id;
        let shared = ProjectAction {
            id: engine.new_action_id("Test").unwrap(),
            name: "Test".into(),
            command: "true".into(),
            ..Default::default()
        };
        engine
            .update_settings(|s| s.project_actions = vec![shared.clone()])
            .unwrap();
        assert_eq!(
            engine.project_actions(&id).unwrap(),
            std::slice::from_ref(&shared)
        );
        let mut own = engine.project_defaults(&id).unwrap();
        own.actions = Some(Vec::new());
        engine.save_project_defaults(&id, &own).unwrap();
        assert!(engine.project_actions(&id).unwrap().is_empty());
        assert_eq!(engine.new_action_id("Test").unwrap(), "test-2");
        // The file's list is read but runs nothing by itself.
        let file =
            r#"{"scripts":[{"name":"Setup","command":"touch x","runOnWorktreeCreate":true}]}"#;
        std::fs::write(root.join("perihelion.json"), file).unwrap();
        assert_eq!(engine.file_actions(&id).unwrap().0.len(), 1);
        assert!(engine.project_actions(&id).unwrap().is_empty());
    }

    #[test]
    fn a_new_worktree_runs_its_action_once_and_a_held_one_never() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("code");
        std::fs::create_dir(&root).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["commit", "-q", "--allow-empty", "-m", "init"],
        ] {
            let done = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .status()
                .unwrap();
            assert!(done.success());
        }
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let id = engine.add_project(&root).unwrap().id;
        let action = ProjectAction {
            id: "up".into(),
            name: "Up".into(),
            command: "true".into(),
            run_on_worktree_create: true,
            run_on_settle: true,
            ..Default::default()
        };
        engine
            .update_settings(|s| s.project_actions = vec![action.clone()])
            .unwrap();
        let mine = engine.create_thread(&id, "a", Isolation::Worktree).unwrap();
        assert_eq!(
            engine.take_worktree_action(&mine.id).unwrap(),
            Some(action.clone())
        );
        assert_eq!(engine.take_worktree_action(&mine.id).unwrap(), None);
        assert_eq!(engine.settle_action(&mine).unwrap(), Some(action.clone()));
        // An agent below Full access asks for one: nothing runs there.
        let theirs = engine
            .create_thread_from(&id, "b", Isolation::Worktree, None)
            .unwrap();
        assert_eq!(engine.take_worktree_action(&theirs.id).unwrap(), None);
        assert_eq!(engine.settle_action(&theirs).unwrap(), None);
        // Nor for another chat beside it, nor for the parts of a chat below
        // Full access.
        let mut beside = mine.clone();
        beside.id = ThreadId::from("beside");
        beside.worktree_path = theirs.worktree_path.clone();
        assert_eq!(engine.settle_action(&beside).unwrap(), None);
        engine
            .set_chat_runtime_mode(&mine.id, RuntimeMode::ApprovalRequired)
            .unwrap();
        let part = engine
            .create_child_thread(&mine, "part", Isolation::Worktree)
            .unwrap();
        assert_eq!(engine.take_worktree_action(&part.id).unwrap(), None);
        assert_eq!(engine.settle_action(&part).unwrap(), None);
        // One in the project's own checkout never settles with a script.
        let here = engine
            .create_thread(&id, "c", Isolation::ProjectRoot)
            .unwrap();
        assert_eq!(engine.settle_action(&here).unwrap(), None);
        assert_eq!(engine.take_worktree_action(&here.id).unwrap(), None);
    }

    #[test]
    fn one_damaged_action_costs_that_action_alone() {
        let saved = r#"{"project_actions":[{"id":"a","name":"A","command":"true","icon":"rocket"},
            {"id":"b","name":"B","command":"true"}],"auto_pull":true}"#;
        let settings: crate::AppSettings = serde_json::from_str(saved).unwrap();
        assert!(settings.auto_pull);
        assert_eq!(settings.project_actions.len(), 1);
        assert_eq!(settings.project_actions[0].id, "b");

        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let id = engine.add_project(dir.path()).unwrap().id;
        engine
            .update_settings(|s| s.project_actions = settings.project_actions.clone())
            .unwrap();
        let key = format!("project_defaults:{id}");
        for (own, left) in [
            (
                r#"[{"id":"c","name":"C","command":"true"},{"icon":"rocket"}]"#,
                1,
            ),
            (r#"[{"icon":"rocket"}]"#, 0),
            (r#""damaged""#, 0),
        ] {
            let text = format!(r#"{{"actions":{own}}}"#);
            engine.store().set_setting(&key, &text).unwrap();
            // Never those of all projects.
            let actions = engine.project_actions(&id).unwrap();
            assert_eq!(actions.len(), left, "{own}");
            assert!(actions.iter().all(|action| action.id == "c"), "{own}");
        }
    }

    #[test]
    fn each_settling_is_told_once_and_old_ones_never() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let [a, b] = ["a", "b"].map(ThreadId::from);
        let told = |settled: [bool; 2]| {
            let chats = [(a.clone(), settled[0]), (b.clone(), settled[1])];
            engine.newly_settled(&chats).unwrap()
        };
        assert!(told([true, false]).is_empty());
        assert_eq!(told([true, true]), std::slice::from_ref(&b));
        assert!(told([true, true]).is_empty());
        assert!(told([false, true]).is_empty());
        assert_eq!(told([true, true]), std::slice::from_ref(&a));
    }

    #[test]
    fn only_fifty_count() {
        let entry = serde_json::json!({"name": "a", "command": "true"});
        let (actions, problems) = read_actions(vec![entry; 52]);
        assert_eq!(actions.len(), MAX_ACTIONS);
        assert_eq!(
            problems,
            ["Only the first 50 actions count; 2 are left out."]
        );
    }
}
