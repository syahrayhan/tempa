//! Project actions, T3 Code's `scripts`: named commands a project runs from a
//! chat, on a new worktree, or when a chat settles.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The most actions one list holds, as in T3 Code.
pub const MAX_ACTIONS: usize = 50;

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
