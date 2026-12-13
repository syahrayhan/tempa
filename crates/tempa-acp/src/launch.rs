//! How to start an agent: launch descriptions, built-in presets and the mock.

use std::path::Path;

/// A command line that starts an ACP agent speaking over stdio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentLaunch {
    /// Display name of the agent.
    pub name: String,
    /// Program to execute: a name looked up on `PATH` or a path.
    pub program: String,
    /// Arguments passed to the program.
    pub args: Vec<String>,
    /// Extra environment variables, added to the inherited environment.
    pub env: Vec<(String, String)>,
}

/// A model an agent preset offers before any session exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetModel {
    /// Model id, as the agent expects it. `default` means "whatever the agent
    /// reports over ACP".
    pub id: String,
    /// Label for menus.
    pub label: String,
}

/// A tunable setting of an agent preset, such as a thought level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetOption {
    /// Stable identifier; matches the agent's config option id.
    pub id: String,
    /// Label for menus.
    pub label: String,
    /// Allowed values, in display order.
    pub values: Vec<String>,
    /// Value used when the user picks nothing; one of `values`.
    pub default: String,
}

/// A known agent the user can pick from a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPreset {
    /// Stable identifier, safe to persist.
    pub id: String,
    /// Label for menus.
    pub label: String,
    /// How to start it.
    pub launch: AgentLaunch,
    /// Setup hints and caveats to show next to the label.
    pub note: String,
    /// Models to offer before a session reports its own list.
    pub models: Vec<PresetModel>,
    /// Tunable settings, such as effort or thought level.
    pub options: Vec<PresetOption>,
}

fn preset(
    id: &str,
    label: &str,
    program: &str,
    args: &[&str],
    note: &str,
    models: &[(&str, &str)],
    options: &[(&str, &str, &[&str], &str)],
) -> AgentPreset {
    AgentPreset {
        id: id.to_owned(),
        label: label.to_owned(),
        launch: AgentLaunch {
            name: label.to_owned(),
            program: program.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            env: Vec::new(),
        },
        note: note.to_owned(),
        models: models
            .iter()
            .map(|(id, label)| PresetModel {
                id: (*id).to_owned(),
                label: (*label).to_owned(),
            })
            .collect(),
        options: options
            .iter()
            .map(|(id, label, values, default)| PresetOption {
                id: (*id).to_owned(),
                label: (*label).to_owned(),
                values: values.iter().map(|v| (*v).to_owned()).collect(),
                default: (*default).to_owned(),
            })
            .collect(),
    }
}

const NPX_NOTE: &str = "Unverified: package name and flags were not tested. Needs Node.js; the first run downloads the adapter.";
const DEFAULT_MODEL: (&str, &str) = ("default", "Default (from the agent)");

/// The built-in agent presets, mirroring T3 Code's providers: Antigravity,
/// Claude Code and Codex (through their ACP adapters), OpenCode, Gemini CLI,
/// Kiro, Cursor, Fx and Pi.
pub fn presets() -> Vec<AgentPreset> {
    vec![
        preset(
            "antigravity",
            "Antigravity",
            "agy",
            &["acp"],
            "Runs `agy acp`. Requires the Antigravity CLI to be installed and signed in.",
            &[
                ("gemini-4-neon", "Gemini 4 Neon"),
                ("gemini-4-carbon", "Gemini 4 Carbon"),
                ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
                ("claude-opus-5-5", "Claude Opus 5.5"),
                ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
            ],
            &[(
                "thought_level",
                "Thought level",
                &["low", "medium", "high", "xhigh"],
                "high",
            )],
        ),
        preset(
            "claude-code",
            "Claude Code",
            "npx",
            &["-y", "@agentclientprotocol/claude-agent-acp"],
            NPX_NOTE,
            &[
                ("claude-opus-4-6", "Claude Opus 4.6"),
                ("claude-sonnet-4-6", "Claude Sonnet 4.6"),
                ("claude-haiku-4-5", "Claude Haiku 4.5"),
            ],
            &[(
                "effort",
                "Effort",
                &["low", "medium", "high", "max"],
                "high",
            )],
        ),
        preset(
            "opencode",
            "OpenCode",
            "opencode",
            &["acp"],
            "Runs `opencode acp`. Requires OpenCode to be installed and configured.",
            &[DEFAULT_MODEL],
            &[
                ("agent", "Agent", &["build", "plan"], "build"),
                (
                    "variant",
                    "Variant",
                    &["default", "low", "medium", "high", "max"],
                    "default",
                ),
            ],
        ),
        preset(
            "codex",
            "Codex",
            "npx",
            &["-y", "@agentclientprotocol/codex-acp"],
            NPX_NOTE,
            &[
                ("gpt-5.4", "GPT-5.4"),
                ("gpt-5.3-codex", "GPT-5.3 Codex"),
                ("o3", "o3"),
            ],
            &[(
                "effort",
                "Effort",
                &["low", "medium", "high", "xhigh"],
                "high",
            )],
        ),
        preset(
            "gemini",
            "Gemini CLI",
            "gemini",
            &["--acp"],
            "Runs `gemini --acp`. Requires the Gemini CLI to be installed and signed in.",
            &[
                ("gemini-2.5-pro", "Gemini 2.5 Pro"),
                ("gemini-2.5-flash", "Gemini 2.5 Flash"),
            ],
            &[],
        ),
        preset(
            "kiro",
            "Kiro",
            "kiro-cli",
            &["acp"],
            "Runs `kiro-cli acp`. Requires the Kiro CLI to be installed and signed in.",
            &[DEFAULT_MODEL],
            &[],
        ),
        preset(
            "cursor",
            "Cursor",
            "cursor-agent",
            &["acp"],
            "Runs `cursor-agent acp`. Requires the Cursor CLI to be installed and signed in.",
            &[DEFAULT_MODEL],
            &[],
        ),
        preset(
            "fx",
            "Fx",
            "fx",
            &["acp"],
            "Runs `fx acp`. Requires Fx to be installed and configured.",
            &[DEFAULT_MODEL],
            &[(
                "effort",
                "Effort",
                &["auto", "low", "medium", "high", "xhigh", "max"],
                "medium",
            )],
        ),
        preset(
            "pi",
            "Pi",
            "pi",
            &["--acp"],
            "Runs `pi --acp`. Requires Pi to be installed and configured.",
            &[DEFAULT_MODEL],
            &[],
        ),
    ]
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Whether the launch program exists: found on `PATH`, or an executable file
/// when `program` contains a path separator.
pub fn is_available(launch: &AgentLaunch) -> bool {
    let program = Path::new(&launch.program);
    if program.components().count() > 1 {
        return is_executable(program);
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    let suffix = std::env::consts::EXE_SUFFIX;
    std::env::split_paths(&paths).any(|dir| {
        is_executable(&dir.join(&launch.program))
            || (!suffix.is_empty()
                && is_executable(&dir.join(format!("{}{suffix}", launch.program))))
    })
}

/// Launch description of the bundled offline demo agent `tempa-mock-agent`.
///
/// Resolves the binary next to the current executable, or in one of the
/// directories above it: cargo places test and example executables a few
/// levels below the profile directory that holds the binaries, and how many
/// levels depends on the cargo version. Falls back to the bare name so it is
/// looked up on `PATH`.
pub fn mock_launch() -> AgentLaunch {
    let file_name = format!("tempa-mock-agent{}", std::env::consts::EXE_SUFFIX);
    let beside = std::env::current_exe().ok().and_then(|exe| {
        exe.ancestors()
            .skip(1)
            .take(5)
            .map(|dir| dir.join(&file_name))
            .find(|candidate| candidate.is_file())
    });
    AgentLaunch {
        name: "Tempa Mock Agent".to_owned(),
        program: beside.map_or(file_name, |p| p.to_string_lossy().into_owned()),
        args: Vec::new(),
        env: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_have_expected_commands() {
        let presets = presets();
        let by_id = |id: &str| presets.iter().find(|p| p.id == id).expect("preset exists");
        assert_eq!(presets.len(), 9);
        assert_eq!(by_id("gemini").launch.program, "gemini");
        assert_eq!(by_id("gemini").launch.args, ["--acp"]);
        assert_eq!(by_id("opencode").launch.args, ["acp"]);
        assert_eq!(by_id("claude-code").launch.program, "npx");
        assert_eq!(
            by_id("claude-code").launch.args,
            ["-y", "@agentclientprotocol/claude-agent-acp"]
        );
        assert_eq!(
            by_id("codex").launch.args,
            ["-y", "@agentclientprotocol/codex-acp"]
        );
    }

    #[test]
    fn presets_carry_models_and_options() {
        let presets = presets();
        let by_id = |id: &str| presets.iter().find(|p| p.id == id).expect("preset exists");
        let ids: Vec<_> = presets.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "antigravity",
                "claude-code",
                "opencode",
                "codex",
                "gemini",
                "kiro",
                "cursor",
                "fx",
                "pi"
            ]
        );

        let agy = by_id("antigravity");
        assert_eq!(
            (agy.launch.program.as_str(), agy.launch.args.as_slice()),
            ("agy", &["acp".to_owned()][..])
        );
        let models: Vec<_> = agy.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            models,
            [
                "gemini-4-neon",
                "gemini-4-carbon",
                "gemini-4-hydrogen",
                "claude-opus-5-5",
                "claude-sonnet-5-5"
            ]
        );
        assert_eq!(agy.options[0].id, "thought_level");
        assert_eq!(agy.options[0].values, ["low", "medium", "high", "xhigh"]);
        assert_eq!(agy.options[0].default, "high");

        let opencode = by_id("opencode");
        assert_eq!(opencode.models[0].id, "default");
        assert_eq!(opencode.options.len(), 2);
        assert_eq!(opencode.options[1].default, "default");
        assert_eq!(by_id("fx").options[0].values.len(), 6);
        assert_eq!(by_id("claude-code").models.len(), 3);
        assert_eq!(by_id("codex").models[2].id, "o3");
        assert_eq!(by_id("gemini").options.len(), 0);
        assert_eq!(by_id("kiro").launch.program, "kiro-cli");
        assert_eq!(by_id("cursor").launch.program, "cursor-agent");
        assert_eq!(by_id("pi").launch.args, ["--acp"]);
    }

    #[test]
    fn option_defaults_are_allowed_values_and_ids_are_unique() {
        let presets = presets();
        for p in &presets {
            assert!(!p.models.is_empty(), "{}", p.id);
            for o in &p.options {
                assert!(o.values.contains(&o.default), "{}:{}", p.id, o.id);
            }
        }
        let mut ids: Vec<_> = presets.iter().map(|p| &p.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), presets.len());
    }

    #[test]
    fn npx_presets_are_marked_unverified() {
        for p in presets() {
            assert_eq!(
                p.launch.program == "npx",
                p.note.contains("Unverified"),
                "{}",
                p.id
            );
        }
    }

    #[test]
    fn missing_program_is_unavailable() {
        let launch = AgentLaunch {
            name: "nope".into(),
            program: "tempa-definitely-not-installed".into(),
            args: vec![],
            env: vec![],
        };
        assert!(!is_available(&launch));
    }

    #[test]
    fn existing_path_is_available() {
        let exe = std::env::current_exe().expect("current exe");
        let launch = AgentLaunch {
            name: "self".into(),
            program: exe.to_string_lossy().into_owned(),
            args: vec![],
            env: vec![],
        };
        assert!(is_available(&launch));
    }
}
