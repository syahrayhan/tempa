//! How to start an agent: launch descriptions, built-in presets and the mock.

use crate::shell_env::resolve_program_nowait;

/// A command line that starts an ACP agent speaking over stdio.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentLaunch {
    /// Display name of the agent.
    pub name: String,
    /// Program to execute: a name looked up on `PATH` or a path.
    pub program: String,
    /// Arguments passed to the program.
    pub args: Vec<String>,
    /// Extra environment variables, added to the inherited environment.
    pub env: Vec<(String, String)>,
    /// Environment variables removed from the inherited environment before
    /// `env` is applied.
    pub env_remove: Vec<String>,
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
    /// The vendor CLI that signs in and reports the account (`claude`, `agy`,
    /// ...). Equals `launch.program` unless the agent runs through an adapter.
    pub cli: String,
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
            env_remove: Vec::new(),
        },
        cli: program.to_owned(),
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

impl AgentPreset {
    fn with_cli(mut self, cli: &str) -> Self {
        self.cli = cli.to_owned();
        self
    }
}

const NPX_NOTE: &str = "Unverified: package name and flags were not tested. Needs Node.js; the first run downloads the adapter.";
const DEFAULT_MODEL: (&str, &str) = ("default", "Default (from the agent)");

/// The built-in ACP agent presets: Antigravity, Claude Code and Codex
/// (through their ACP adapters), OpenCode, Gemini CLI, Kiro, Fx and Pi.
pub fn presets() -> Vec<AgentPreset> {
    vec![
        preset(
            "antigravity",
            "Antigravity",
            "agy",
            &["acp"],
            "Runs `agy acp` on its own Perihelion account: sign in under Settings → Providers. Your terminal sign-in is not used or changed.",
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
                ("claude-fable-5-2", "Claude Fable 5.2"),
                ("claude-opus-5-5", "Claude Opus 5.5"),
                ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
                ("claude-haiku-5-5", "Claude Haiku 5.5"),
            ],
            &[(
                "effort",
                "Effort",
                &["low", "medium", "high", "max"],
                "high",
            )],
        )
        .with_cli("claude"),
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
        )
        .with_cli("codex"),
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
        muse(),
    ]
}

/// Muse Code speaks no ACP: this program runs as its adapter, see
/// [`crate::muse`].
fn muse() -> AgentPreset {
    let own = std::env::current_exe().map_or_else(
        |_| "perihelion".to_owned(),
        |exe| exe.to_string_lossy().into_owned(),
    );
    let mut preset = preset(
        "muse",
        "Muse Code",
        &own,
        &[crate::muse::SUBCOMMAND, "muse", "muse"],
        "Runs `muse serve`. Requires Muse Code to be installed; sign in with `muse login`.",
        &[DEFAULT_MODEL],
        &[(
            "reasoning_effort",
            "Reasoning",
            &["low", "medium", "high", "xhigh", "max"],
            "high",
        )],
    )
    .with_cli("muse");
    // A key counts only when it is set for this agent in Settings.
    preset.launch.env_remove = vec!["META_API_KEY".to_owned()];
    preset
}

/// Whether the launch program exists: found on the login-shell `PATH`, or an
/// executable file when `program` contains a path separator.
///
/// Never waits for the login shell, so it is safe on the UI thread. Until the
/// background warm-up (see [`crate::login_path`]) has finished it searches the
/// inherited `PATH` and the usual tool directories only.
pub fn is_available(launch: &AgentLaunch) -> bool {
    resolve_program_nowait(&launch.program).is_some()
}

/// Like [`is_available`] for a preset. A preset that runs through `npx` is
/// only available when its vendor CLI is installed too: `npx` alone says
/// nothing about the agent.
pub fn is_preset_available(preset: &AgentPreset) -> bool {
    let needs = match crate::muse::program_of(&preset.launch) {
        Some(program) => Some(program),
        None => (preset.launch.program == "npx").then_some(preset.cli.as_str()),
    };
    is_available(&preset.launch) && needs.is_none_or(|cli| resolve_program_nowait(cli).is_some())
}

/// Launch description of the bundled offline demo agent `perihelion-mock-agent`.
///
/// Resolves the binary next to the current executable, or in one of the
/// directories above it: cargo places test and example executables a few
/// levels below the profile directory that holds the binaries, and how many
/// levels depends on the cargo version. Falls back to the bare name so it is
/// looked up on `PATH`.
pub fn mock_launch() -> AgentLaunch {
    let file_name = format!("perihelion-mock-agent{}", std::env::consts::EXE_SUFFIX);
    let beside = std::env::current_exe().ok().and_then(|exe| {
        exe.ancestors()
            .skip(1)
            .take(5)
            .map(|dir| dir.join(&file_name))
            .find(|candidate| candidate.is_file())
    });
    AgentLaunch {
        name: "Perihelion Mock Agent".to_owned(),
        program: beside.map_or(file_name, |p| p.to_string_lossy().into_owned()),
        args: Vec::new(),
        env: Vec::new(),
        env_remove: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_have_expected_commands() {
        let presets = presets();
        let by_id = |id: &str| presets.iter().find(|p| p.id == id).expect("preset exists");
        assert_eq!(presets.len(), 10);
        let muse = by_id("muse");
        assert_eq!(muse.launch.args, ["agent-adapter", "muse", "muse"]);
        assert_eq!(muse.launch.env_remove, ["META_API_KEY"]);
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
                "pi",
                "muse"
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
        assert_eq!(by_id("claude-code").models.len(), 4);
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
    fn every_preset_names_its_vendor_cli() {
        for p in presets() {
            assert!(!p.cli.is_empty(), "{}", p.id);
            // An adapter is not the vendor's program.
            if p.launch.program == "npx" || crate::muse::program_of(&p.launch).is_some() {
                assert_ne!(p.cli, p.launch.program, "{}", p.id);
            } else {
                assert_eq!(p.cli, p.launch.program, "{}", p.id);
            }
        }
        let presets = presets();
        let cli = |id: &str| presets.iter().find(|p| p.id == id).map(|p| p.cli.as_str());
        assert_eq!(cli("claude-code"), Some("claude"));
        assert_eq!(cli("codex"), Some("codex"));
    }

    #[test]
    fn npx_preset_needs_its_vendor_cli() {
        let mut p = presets()
            .into_iter()
            .find(|p| p.id == "codex")
            .expect("codex preset");
        p.launch.program = std::env::current_exe()
            .expect("current exe")
            .to_string_lossy()
            .into_owned();
        assert!(
            is_preset_available(&p),
            "non-npx launch needs no vendor CLI"
        );
        p.launch.program = "npx".to_owned();
        p.cli = "perihelion-definitely-not-installed".to_owned();
        assert!(!is_preset_available(&p));
    }

    #[test]
    fn muse_needs_its_own_program_and_takes_a_chosen_one() {
        let mut muse = muse();
        muse.launch.program = std::env::current_exe()
            .expect("current exe")
            .to_string_lossy()
            .into_owned();
        assert!(crate::muse::set_program(
            &mut muse.launch,
            "perihelion-definitely-not-installed"
        ));
        assert!(!is_preset_available(&muse));
        let own = muse.launch.program.clone();
        assert!(crate::muse::set_program(&mut muse.launch, &own));
        assert!(is_preset_available(&muse));
        let mut other = presets().remove(0).launch;
        assert!(!crate::muse::set_program(&mut other, "x"));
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
            program: "perihelion-definitely-not-installed".into(),
            args: vec![],
            env: vec![],
            env_remove: vec![],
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
            env_remove: vec![],
        };
        assert!(is_available(&launch));
    }
}
