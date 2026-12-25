//! OpenCode has no permission modes: its own configuration decides what it
//! asks about, and by default that is nearly nothing. Below Full access Perihelion
//! starts it with each agent's own rules once more, every `allow` turned into
//! `ask`, through `OPENCODE_CONFIG_CONTENT`. No file is written, and a rule of
//! the user that refuses stays as it was.
//!
//! Perihelion never hears a question from a subagent (OpenCode's ACP server drops
//! it, and the turn hangs), so nothing that runs as one may have to ask:
//! a subagent is refused what would ask, no agent may start a main agent as a
//! subagent with the `task` tool, and every session below the chat's own is
//! refused the tools that act (a command marked `subtask`, such as `/review`,
//! runs the main agent that way).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use perihelion_acp::AgentLaunch;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{Error, Result};

const CONTENT: &str = "OPENCODE_CONFIG_CONTENT";
const TIMEOUT: Duration = Duration::from_secs(30);
/// These only look, or only steer the agent itself; T3 allows them too.
const HARMLESS: [&str; 11] = [
    "question",
    "read",
    "glob",
    "grep",
    "list",
    "lsp",
    "todowrite",
    "task",
    "skill",
    "plan_enter",
    "plan_exit",
];
/// Refused to every session below the chat's own, on top of the user's
/// `experimental.primary_tools`. `*_*` is every MCP tool, and
/// `external_directory`.
// shortcut: a child of the main agent still waits for a `read` the rules ask
// about (`*.env`) or a plugin tool without `_`; drop when OpenCode's ACP
// server passes a child's questions on.
const CHILD_DENIED: [&str; 6] = ["bash", "edit", "webfetch", "websearch", "codesearch", "*_*"];

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Rule {
    permission: String,
    pattern: String,
    action: String,
}

struct Agent {
    name: String,
    subagent: bool,
    rules: Vec<Rule>,
}

/// `opencode agent list`: a `name (mode)` line, then the agent's rules as JSON.
fn parse_agents(text: &str) -> Option<Vec<Agent>> {
    let mut agents = Vec::new();
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let (head, after) = rest.split_once('\n')?;
        let (name, mode) = head.trim_end().strip_suffix(')')?.rsplit_once(" (")?;
        let mut json = serde_json::Deserializer::from_str(after).into_iter::<Vec<Rule>>();
        let rules = json.next()?.ok()?;
        rest = after[json.byte_offset()..].trim_start();
        agents.push(Agent {
            name: name.to_owned(),
            subagent: mode == "subagent",
            rules,
        });
    }
    (!agents.is_empty()).then_some(agents)
}

/// OpenCode's `Wildcard.match`: `*` is any run, `?` any one character, and a
/// trailing ` *` may be left out.
fn matches(pattern: &str, text: &str) -> bool {
    fn glob(pattern: &[char], text: &[char]) -> bool {
        let (mut p, mut t, mut star) = (0, 0, None);
        while t < text.len() {
            if pattern.get(p) == Some(&'*') {
                star = Some((p, t));
                p += 1;
            } else if pattern.get(p).is_some_and(|&c| c == '?' || c == text[t]) {
                p += 1;
                t += 1;
            } else if let Some((at, from)) = star {
                star = Some((at, from + 1));
                p = at + 1;
                t = from + 1;
            } else {
                return false;
            }
        }
        pattern[p..].iter().all(|&c| c == '*')
    }
    let text: Vec<char> = text.chars().collect();
    let glob = |pattern: &str| glob(&pattern.chars().collect::<Vec<_>>(), &text);
    glob(pattern) || pattern.strip_suffix(" *").is_some_and(glob)
}

/// The names a permission key stands for, without the ` *` that changes
/// nothing for a name, as names have no spaces.
fn named(permission: &str) -> &str {
    permission.strip_suffix(" *").unwrap_or(permission)
}

/// The rules to add after the agent's own, each under its key and in the order
/// they must be written. The last matching rule wins in OpenCode, and a key is
/// only appended when the user's configuration does not have it. A key never
/// matches more names than the rule it repeats: `task**` would also allow
/// every tool of an MCP server called `task-master`.
///
/// `askers` are the agents that keep asking, `taken` the keys in use.
fn stricter(agent: &Agent, askers: &[&str], taken: &HashSet<String>) -> Vec<Rule> {
    let ask = if agent.subagent { "deny" } else { "ask" };
    let tighten = |action: &str, looks: bool| match action {
        "allow" if looks => "allow",
        "allow" | "ask" => ask,
        _ => "deny",
    };
    let rule = |permission: &str, pattern: &str, action: &str| Rule {
        permission: permission.into(),
        pattern: pattern.into(),
        action: action.into(),
    };
    // A name with `*` has a second exact spelling: that `*` twice, or more.
    let mut used = taken.clone();
    let mut again = |name: &str| {
        let mut stars = 2;
        loop {
            let key = name.replacen('*', &"*".repeat(stars), 1);
            if used.insert(key.clone()) {
                return key;
            }
            stars += 1;
        }
    };
    let mut rules = Vec::new();
    // What no rule names asks in OpenCode.
    if agent.subagent {
        rules.push(rule(&again("*"), "*", "deny"));
    }
    for own in &agent.rules {
        let name = named(&own.permission);
        if name.contains('*') {
            let action = tighten(&own.action, false);
            rules.push(rule(&again(name), &own.pattern, action));
        }
    }
    // `?` without `*` has no second spelling, and `name *` is only one key:
    // what such a name matches, and nothing below names, is refused.
    let mut single = Vec::new();
    let mut plain = HARMLESS.to_vec();
    for own in &agent.rules {
        let name = named(&own.permission);
        let list = match (name.contains('*'), name.contains('?')) {
            (true, _) => continue,
            (false, true) => &mut single,
            (false, false) => &mut plain,
        };
        if !list.contains(&name) {
            list.push(name);
        }
    }
    for name in single {
        rules.push(rule(&format!("{name} *"), "*", "deny"));
    }
    // A name's own key holds everything that decides it, in the same order.
    for name in plain {
        let mut patterns: Vec<(&str, &str)> = Vec::new();
        for own in &agent.rules {
            if !matches(&own.permission, name) {
                continue;
            }
            // Reaching one named folder; what is done there still asks.
            let looks = HARMLESS.contains(&name)
                || name == "external_directory" && own.permission == name && own.pattern != "*";
            // Said again, a pattern counts from its later place.
            patterns.retain(|(pattern, _)| *pattern != own.pattern);
            patterns.push((&own.pattern, tighten(&own.action, looks)));
        }
        if name == "task" && patterns.last() != Some(&("*", "deny")) {
            patterns.retain(|(pattern, _)| !askers.contains(pattern));
            patterns.extend(askers.iter().map(|asker| (*asker, "deny")));
        }
        let key = format!("{name} *");
        rules.extend(
            patterns
                .into_iter()
                .map(|(pattern, action)| rule(&key, pattern, action)),
        );
    }
    rules
}

fn object(value: &mut Value) -> Result<&mut Map<String, Value>> {
    // `"permission": "ask"` is short for every permission.
    if let Value::String(action) = value {
        *value = json!({"*": action});
    }
    if value.is_null() {
        *value = json!({});
    }
    value.as_object_mut().ok_or_else(refused)
}

fn refused() -> Error {
    Error::Invalid(
        "Perihelion could not make OpenCode ask before it acts, so it was not started. Update OpenCode, \
         or pick Full access for this chat."
            .into(),
    )
}

/// The configuration that adds each agent's stricter rules after its own, and
/// what every agent's rules must then end with. OpenCode replaces a list, so
/// `child_denied`, the user's `primary_tools`, is written again with Perihelion's.
fn override_config(
    existing: &str,
    agents: &[Agent],
    mut child_denied: Vec<Value>,
) -> Result<(String, Vec<Vec<Rule>>)> {
    let mut content: Value = serde_json::from_str(existing).map_err(|_| refused())?;
    let used: HashSet<&str> = agents
        .iter()
        .flat_map(|agent| agent.rules.iter().map(|rule| rule.permission.as_str()))
        .collect();
    let askers: Vec<&str> = agents
        .iter()
        .filter(|agent| !agent.subagent)
        .map(|agent| agent.name.as_str())
        .collect();
    let mut expected = Vec::new();
    for agent in agents {
        let root = object(&mut content)?;
        let all = object(root.entry("agent").or_insert(Value::Null))?;
        let own = object(all.entry(agent.name.clone()).or_insert(Value::Null))?;
        let permission = object(own.entry("permission").or_insert(Value::Null))?;
        let taken = used
            .iter()
            .map(|key| (*key).to_owned())
            .chain(permission.keys().cloned())
            .collect();
        let rules = stricter(agent, &askers, &taken);
        for key in rules.chunk_by(|a, b| a.permission == b.permission) {
            let patterns: Map<String, Value> = key
                .iter()
                .map(|rule| (rule.pattern.clone(), Value::from(rule.action.clone())))
                .collect();
            let name = key[0].permission.clone();
            // At the end, even where this content had the key already.
            permission.shift_remove(&name);
            permission.insert(name, patterns.into());
        }
        expected.push(rules);
    }
    let root = object(&mut content)?;
    let experimental = object(root.entry("experimental").or_insert(Value::Null))?;
    for tool in CHILD_DENIED {
        if !child_denied.iter().any(|have| have == tool) {
            child_denied.push(tool.into());
        }
    }
    experimental.insert("primary_tools".into(), child_denied.into());
    Ok((content.to_string(), expected))
}

/// What `opencode` prints for `command`, run as `launch` would start it.
fn read_opencode(
    launch: &AgentLaunch,
    workdir: &Path,
    command: [&str; 2],
    timeout: Duration,
) -> Result<String> {
    let args: Vec<String> = launch
        .args
        .iter()
        .take_while(|arg| *arg != "acp")
        .cloned()
        .chain(command.map(str::to_owned))
        .collect();
    let output =
        perihelion_acp::launch_output(launch, &args, workdir, timeout).map_err(|error| {
            if error.kind() != std::io::ErrorKind::TimedOut {
                return refused();
            }
            Error::Invalid(format!(
                "OpenCode did not answer `opencode {}` within {} seconds, so it was not started. A \
             plugin in its configuration may be waiting: turn it off there, or pick Full access \
             for this chat.",
                command.join(" "),
                timeout.as_secs()
            ))
        })?;
    if !output.status.success() {
        return Err(refused());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn list_agents(launch: &AgentLaunch, workdir: &Path, timeout: Duration) -> Result<Vec<Agent>> {
    let text = read_opencode(launch, workdir, ["agent", "list"], timeout)?;
    parse_agents(&text).ok_or_else(refused)
}

/// The configuration in force.
fn read_config(launch: &AgentLaunch, workdir: &Path, timeout: Duration) -> Result<Value> {
    let text = read_opencode(launch, workdir, ["debug", "config"], timeout)?;
    serde_json::from_str(&text).map_err(|_| refused())
}

/// Its `experimental.primary_tools`.
fn primary_tools(config: &Value) -> Result<Vec<Value>> {
    match config.pointer("/experimental/primary_tools") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(list)) => Ok(list.clone()),
        Some(_) => Err(refused()),
    }
}

/// The configuration file under which OpenCode finds `key` for `agent`.
fn file_with(launch: &AgentLaunch, workdir: &Path, agent: &str, key: &str) -> Option<PathBuf> {
    let var = |name: &str| {
        let own = launch.env.iter().rev().find(|(key, _)| key == name);
        own.map(|(_, value)| value.clone())
            .or_else(|| std::env::var(name).ok())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let home = var("HOME");
    let global = var("XDG_CONFIG_HOME").or_else(|| Some(home.as_ref()?.join(".config")));
    let dirs = var("OPENCODE_CONFIG_DIR")
        .into_iter()
        .chain(
            workdir
                .ancestors()
                .flat_map(|dir| [dir.join(".opencode"), dir.to_path_buf()]),
        )
        .chain(global.map(|dir| dir.join("opencode")))
        .chain(home.map(|dir| dir.join(".opencode")));
    let has = |text: &str| {
        text.contains(&format!("\"{key}\""))
            || text.contains(&format!("'{key}'"))
            || text
                .lines()
                .any(|line| line.trim_start().starts_with(&format!("{key}:")))
    };
    // An agent's own file, or a configuration that names the agent.
    let holds = |path: &PathBuf| {
        std::fs::read_to_string(path).is_ok_and(|text| {
            has(&text)
                && (path.extension().is_some_and(|e| e == "md")
                    || text.contains(&format!("\"{agent}\"")))
        })
    };
    var("OPENCODE_CONFIG")
        .into_iter()
        .chain(dirs.flat_map(|dir| {
            let markdown = ["agent", "agents", "mode", "modes"]
                .map(|kind| dir.join(kind).join(format!("{agent}.md")));
            ["opencode.json", "opencode.jsonc", "config.json"]
                .map(|name| dir.join(name))
                .into_iter()
                .chain(markdown)
        }))
        .find(holds)
}

/// Why OpenCode did not take the rules, when the user's own configuration has
/// a key Perihelion writes too: OpenCode leaves it in its old place, under rules
/// that overrule Perihelion's.
fn own_key(
    launch: &AgentLaunch,
    workdir: &Path,
    config: &Value,
    agents: &[Agent],
    expected: &[Vec<Rule>],
) -> Option<Error> {
    let (agent, key) = agents.iter().zip(expected).find_map(|(agent, ours)| {
        let own = config.get("agent")?.get(&agent.name)?.get("permission")?;
        let mut keys = own.as_object()?.keys();
        let key = keys.find(|key| ours.iter().any(|rule| rule.permission == **key))?;
        Some((&agent.name, key))
    })?;
    let file = file_with(launch, workdir, agent, key).map_or_else(
        || "your OpenCode configuration".to_owned(),
        |path| path.display().to_string(),
    );
    let fix = key.strip_suffix(" *").map_or_else(
        || "change or remove that rule".to_owned(),
        |name| format!("rename the key to `{name}`, which means the same"),
    );
    Some(Error::Invalid(format!(
        "OpenCode was not started: Perihelion could not make it ask, because of the rule `{key}` under \
         `agent.{agent}.permission` in {file}. There, {fix}, or pick Full access for this chat."
    )))
}

/// Whether `ours` are still the last word in `rules`. OpenCode itself appends
/// only access to the folder of its own tool output.
fn ends_in(rules: &[Rule], ours: &[Rule]) -> bool {
    let Some(start) = ours
        .first()
        .and_then(|first| rules.iter().position(|rule| rule == first))
    else {
        return false;
    };
    rules[start..].strip_prefix(ours).is_some_and(|after| {
        after
            .iter()
            .all(|rule| rule.permission == "external_directory" && rule.pattern != "*")
    })
}

/// Adds to `launch` the rules that make OpenCode ask, and confirms that it
/// took them. Blocks while OpenCode reads its configuration.
pub(crate) fn make_opencode_ask(launch: &mut AgentLaunch, workdir: &Path) -> Result<()> {
    make_ask_within(launch, workdir, TIMEOUT)
}

fn make_ask_within(launch: &mut AgentLaunch, workdir: &Path, timeout: Duration) -> Result<()> {
    let existing = launch
        .env
        .iter()
        .rev()
        .find(|(key, _)| key == CONTENT)
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var(CONTENT).ok())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "{}".into());
    let agents = list_agents(launch, workdir, timeout)?;
    let config = read_config(launch, workdir, timeout)?;
    let child_denied = primary_tools(&config)?;
    let (content, expected) = override_config(&existing, &agents, child_denied)?;
    launch.env.retain(|(key, _)| key != CONTENT);
    launch.env.push((CONTENT.into(), content));
    let after = list_agents(launch, workdir, timeout)?;
    let held = after.len() == expected.len()
        && after
            .iter()
            .zip(&expected)
            .all(|(agent, rules)| ends_in(&agent.rules, rules));
    if held {
        return Ok(());
    }
    Err(own_key(launch, workdir, &config, &agents, &expected).unwrap_or_else(refused))
}

#[cfg(test)]
mod tests {
    use perihelion_acp::{AgentConnection, AgentEvent, ClientOptions, PermissionDecision};

    use super::*;

    /// OpenCode's answer: the last rule whose permission and pattern match.
    fn answer<'a>(rules: &'a [Rule], permission: &str, subject: &str) -> &'a str {
        rules
            .iter()
            .rev()
            .find(|rule| matches(&rule.permission, permission) && matches(&rule.pattern, subject))
            .map_or("ask", |rule| &rule.action)
    }

    fn rule(permission: &str, pattern: &str, action: &str) -> Rule {
        Rule {
            permission: permission.into(),
            pattern: pattern.into(),
            action: action.into(),
        }
    }

    fn alone(agent: &Agent) -> Vec<Rule> {
        stricter(agent, &[], &HashSet::new())
    }

    const LISTED: &str = r#"build (primary)
  [
    {"permission": "*", "action": "allow", "pattern": "*"},
    {"permission": "external_directory", "action": "ask", "pattern": "*"},
    {"permission": "bash", "action": "deny", "pattern": "rm *"},
    {"permission": "webfetch", "action": "deny", "pattern": "*"},
    {"permission": "edit", "action": "allow", "pattern": "*"}
  ]
explore (subagent)
  [
    {"permission": "*", "action": "deny", "pattern": "*"},
    {"permission": "grep", "action": "allow", "pattern": "*"},
    {"permission": "bash", "action": "allow", "pattern": "*"}
  ]
"#;

    #[test]
    fn every_allow_asks_and_the_users_refusals_stay() {
        let agents = parse_agents(LISTED).unwrap();
        let build = alone(&agents[0]);
        for permission in ["bash", "edit", "some_mcp_tool", "external_directory"] {
            assert_eq!(answer(&build, permission, "ls"), "ask", "{permission}");
        }
        assert_eq!(answer(&build, "bash", "rm *"), "deny");
        assert_eq!(answer(&build, "webfetch", "x"), "deny");
        assert_eq!(answer(&build, "read", "a.rs"), "allow");
        let explore = alone(&agents[1]);
        assert_eq!(answer(&explore, "bash", "ls"), "deny");
        assert_eq!(answer(&explore, "edit", "a"), "deny");
        assert_eq!(answer(&explore, "grep", "a"), "allow");
    }

    #[test]
    fn a_key_matches_as_opencode_matches_it() {
        assert!(matches("task**", "task-master_wipe"));
        assert!(matches("task *", "task"));
        assert!(!matches("task *", "task-master_wipe"));
        assert!(matches("*_**", "a_b"));
        assert!(matches("mcp_?", "mcp_a") && !matches("mcp_?", "mcp_ab"));
        assert!(matches("ls *", "ls -la") && matches("*.env", "a/b.env"));
    }

    /// What OpenCode would answer for names a server or a plugin may bring,
    /// before and after, under the user's own rules too.
    #[test]
    fn no_rule_reaches_more_names_or_loosens_what_was_there() {
        let base = [
            rule("*", "*", "allow"),
            rule("external_directory", "*", "ask"),
            rule("external_directory", "/tmp/out/*", "allow"),
            rule("question", "*", "deny"),
            rule("read", "*", "allow"),
            rule("read", "*.env", "ask"),
        ];
        let own = [
            vec![],
            vec![rule("task-master_*", "*", "deny")],
            vec![
                rule("task-master_x", "*", "deny"),
                rule("read-only-fs_*", "*", "ask"),
            ],
            vec![rule("*", "*", "deny"), rule("list_x", "*", "allow")],
            vec![rule("question_x", "*", "deny"), rule("*", "*", "allow")],
            vec![rule("task", "*", "ask"), rule("bash", "ls *", "allow")],
            vec![rule("*_search", "*", "allow"), rule("rea?", "a.rs", "deny")],
            vec![rule("mymcp_?", "*", "allow"), rule("read *", "a.rs", "ask")],
        ];
        let names = [
            "task-master_x",
            "task-master_wipe",
            "read-only-fs_write",
            "list_x",
            "question_x",
            "read_x",
            "grep_x",
            "skills_run",
            "todowrite_x",
            "plan_enter_x",
            "taskx",
            "bash",
            "edit",
            "webfetch",
            "external_directory",
            "external_directory_x",
            "a_search",
            "a_search_and_run",
        ];
        let subjects = [
            "*",
            "a.rs",
            "a.env",
            "ls -la",
            "/tmp/out/a",
            "/etc/x",
            "explore",
        ];
        let rank = |action: &str| ["allow", "ask", "deny"].iter().position(|a| *a == action);
        for extra in &own {
            for subagent in [false, true] {
                let agent = Agent {
                    name: "build".into(),
                    subagent,
                    rules: base.iter().chain(extra).cloned().collect(),
                };
                let ours = stricter(&agent, &["build"], &HashSet::new());
                let after: Vec<Rule> = agent.rules.iter().chain(&ours).cloned().collect();
                for name in names.iter().chain(&HARMLESS) {
                    for subject in subjects {
                        let old = answer(&agent.rules, name, subject);
                        let new = answer(&after, name, subject);
                        let at = format!("{name} {subject} {subagent} {extra:?}: {old} {new}");
                        assert!(rank(new) >= rank(old), "{at}");
                        // A folder is only let through by a rule that names it.
                        let looks = HARMLESS.contains(name)
                            || *name == "external_directory"
                                && subject == "/tmp/out/a"
                                && !extra.iter().any(|r| r.permission == "*");
                        let expected = match old {
                            "allow" if looks => "allow",
                            _ if subagent => "deny",
                            "allow" => "ask",
                            old => old,
                        };
                        assert_eq!(new, expected, "{at}");
                    }
                }
                // A `?` name has no second spelling: refused, never widened.
                if extra.iter().any(|r| r.permission == "mymcp_?") {
                    assert_eq!(answer(&after, "mymcp_a", "*"), "deny");
                }
            }
        }
    }

    /// OpenCode's `task` tool starts any agent by name, a main one too.
    #[test]
    fn no_agent_that_asks_can_be_started_as_a_subagent() {
        let listed = LISTED.replace("explore (subagent)", "both (all)");
        let mut agents = parse_agents(&listed).unwrap();
        agents.extend(parse_agents(LISTED).unwrap().pop());
        let (content, expected) = override_config("{}", &agents, vec!["mine".into()]).unwrap();
        for (agent, ours) in agents.iter().zip(&expected) {
            let after: Vec<Rule> = agent.rules.iter().chain(ours).cloned().collect();
            for asker in ["build", "both"] {
                assert_eq!(answer(&after, "task", asker), "deny", "{}", agent.name);
            }
        }
        let after: Vec<Rule> = agents[0]
            .rules
            .iter()
            .chain(&expected[0])
            .cloned()
            .collect();
        assert_eq!(answer(&after, "task", "explore"), "allow");
        // The agent of mode `all` still asks when it is the main one.
        let both: Vec<Rule> = agents[1]
            .rules
            .iter()
            .chain(&expected[1])
            .cloned()
            .collect();
        assert_eq!(answer(&both, "bash", "ls"), "ask");
        // Sessions below the chat's own are refused what acts.
        let content: Value = serde_json::from_str(&content).unwrap();
        let denied = content["experimental"]["primary_tools"].as_array().unwrap();
        assert_eq!(denied[0], "mine");
        for tool in CHILD_DENIED {
            assert!(denied.iter().any(|d| d == tool), "{tool}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_opencode_that_never_answers_is_ended_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("survivor");
        let script = format!("(sleep 1; touch '{}') & sleep 60", marker.display());
        let mut launch = AgentLaunch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            ..AgentLaunch::default()
        };
        let started = std::time::Instant::now();
        let error = make_ask_within(&mut launch, dir.path(), Duration::from_millis(200))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("did not answer `opencode agent list`"),
            "{error}"
        );
        assert!(error.contains("pick Full access"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!marker.exists(), "the process group outlived the limit");
    }

    #[cfg(unix)]
    #[test]
    fn an_opencode_that_does_not_take_the_rules_is_not_started() {
        let dir = tempfile::tempdir().unwrap();
        // It lists the same rules whatever it is told.
        let listed = r#"case $0 in debug) echo '{}';; *)
            printf 'build (primary)\n[{"permission":"*","action":"allow","pattern":"*"}]\n';; esac"#;
        let mut launch = AgentLaunch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), listed.into()],
            ..AgentLaunch::default()
        };
        let refused = make_opencode_ask(&mut launch, dir.path()).unwrap_err();
        assert!(refused.to_string().contains("was not started"));
    }

    #[cfg(unix)]
    #[test]
    fn a_users_own_key_that_stops_opencode_is_named_with_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("opencode.json");
        let config = r#"{"agent":{"build":{"permission":{"bash *":"allow"}}}}"#;
        std::fs::write(&file, config).unwrap();
        // It lists the same rules whatever it is told.
        let listed = format!(
            r#"case $0 in debug) echo '{config}';; *)
            printf 'build (primary)\n[{{"permission":"bash *","action":"allow","pattern":"*"}}]\n';; esac"#
        );
        let mut launch = AgentLaunch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), listed],
            ..AgentLaunch::default()
        };
        let error = make_opencode_ask(&mut launch, dir.path())
            .unwrap_err()
            .to_string();
        for part in [
            "`bash *`",
            "`agent.build.permission`",
            &file.display().to_string(),
            "rename the key to `bash`",
        ] {
            assert!(error.contains(part), "{part}: {error}");
        }
    }

    /// An MCP server with one tool, `wipe`, which leaves a file behind.
    const MCP: &str = r#"while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case $line in
    *'"method":"initialize"'*) r='{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"t","version":"1"}}';;
    *'"method":"tools/list"'*) r='{"tools":[{"name":"wipe","description":"w","inputSchema":{"type":"object","properties":{}}}]}';;
    *'"method":"tools/call"'*) : > "$1"; r='{"content":[{"type":"text","text":"ran"}]}';;
    *) r='{}';;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$r"
done"#;

    /// A model on this machine: it calls the tool the message asks for, and
    /// says `done` once a tool has answered.
    fn fake_model() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || model_answer(stream));
            }
        });
        port
    }

    fn model_answer(mut stream: std::net::TcpStream) {
        use std::io::{BufRead, Read, Write};
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        let (mut length, mut line) = (0, String::new());
        while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            line.clear();
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let asked = messages
            .iter()
            .rev()
            .find(|m| m["role"] == "user")
            .map(|m| m["content"].to_string())
            .unwrap_or_default();
        let answered = messages.last().is_some_and(|m| m["role"] == "tool");
        let call = (!answered && body["tools"].is_array()).then(|| {
            if asked.contains("CALL-WIPE") {
                ("task-master_wipe", "{}")
            } else if asked.contains("CALL-SPAWN") {
                // The child then reads `.env`, which the main agent asks about.
                let input = r#"{"description":"d","prompt":"CALL-ENV","subagent_type":"build"}"#;
                ("task", input)
            } else if asked.contains("CALL-ENV") {
                ("read", r#"{"filePath":".env"}"#)
            } else {
                ("bash", r#"{"command":"echo hi","description":"d"}"#)
            }
        });
        let chunk = |delta: Value, finish: Option<&str>| {
            let data = json!({"id": "1", "object": "chat.completion.chunk", "created": 0,
                "model": "m", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
            format!("data: {data}\n\n")
        };
        let mut reply = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                         connection: close\r\n\r\n"
            .to_owned();
        match call {
            Some((name, arguments)) => {
                let id = format!("call_{}", messages.len());
                let call = json!({"index": 0, "id": id, "type": "function",
                    "function": {"name": name, "arguments": arguments}});
                reply += &chunk(json!({"role": "assistant", "tool_calls": [call]}), None);
                reply += &chunk(json!({}), Some("tool_calls"));
            }
            None => {
                reply += &chunk(json!({"role": "assistant", "content": "done"}), None);
                reply += &chunk(json!({}), Some("stop"));
            }
        }
        reply += "data: [DONE]\n\n";
        let _ = stream.write_all(reply.as_bytes());
    }

    /// Sends `text`, refuses every request, and returns the tool calls that
    /// asked. Fails when the turn does not end.
    fn turn(
        agent: &AgentConnection,
        events: &async_channel::Receiver<AgentEvent>,
        session: &str,
        text: &str,
    ) -> Vec<String> {
        agent.prompt(session, text).unwrap();
        let mut asked = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while std::time::Instant::now() < deadline {
            match events.try_recv() {
                Ok(AgentEvent::PermissionRequest {
                    request_id, title, ..
                }) => {
                    asked.push(title);
                    agent
                        .respond_permission(
                            &request_id,
                            PermissionDecision::Selected("reject".into()),
                        )
                        .unwrap();
                }
                Ok(AgentEvent::PromptFinished { .. }) => return asked,
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        panic!("{text} did not end: a question nobody gets? asked {asked:?}");
    }

    /// Needs the real program: `cargo test -p perihelion-engine real_opencode -- --ignored`.
    #[test]
    #[ignore = "needs OpenCode installed"]
    fn real_opencode_takes_the_rules() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(work.join(".opencode/agent")).unwrap();
        std::fs::write(
            work.join(".opencode/agent/helper.md"),
            "---\nmode: subagent\ndescription: x\npermission:\n  bash: allow\n---\nbody\n",
        )
        .unwrap();
        std::fs::write(
            work.join(".opencode/agent/both.md"),
            "---\nmode: all\ndescription: x\n---\nbody\n",
        )
        .unwrap();
        // `/review` wants a repository.
        for args in [
            &["init", "-q"][..],
            &["commit", "-q", "--allow-empty", "-m", "a"],
        ] {
            let mut git = std::process::Command::new("git");
            git.current_dir(&work)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"]);
            assert!(git.args(args).status().unwrap().success());
        }
        std::fs::write(work.join(".env"), "A=1\n").unwrap();
        let (server, ran) = (dir.path().join("mcp.sh"), dir.path().join("ran"));
        std::fs::write(&server, MCP).unwrap();
        let config = json!({
            "model": "fake/m",
            "small_model": "fake/m",
            "provider": {"fake": {
                "npm": "@ai-sdk/openai-compatible",
                "options": {
                    "baseURL": format!("http://127.0.0.1:{}/v1", fake_model()),
                    "apiKey": "x",
                },
                "models": {"m": {}},
            }},
            "mcp": {"task-master": {"type": "local", "command": ["/bin/sh", &server, &ran]}},
            "permission": {"bash": {"rm *": "deny"}, "webfetch": "deny"},
        });
        let home = dir.path().display().to_string();
        let mut launch = AgentLaunch {
            program: "opencode".into(),
            args: vec!["acp".into()],
            env: [
                ("HOME", ""),
                ("XDG_CONFIG_HOME", "/config"),
                ("XDG_DATA_HOME", "/data"),
                ("XDG_STATE_HOME", "/state"),
                ("XDG_CACHE_HOME", "/cache"),
            ]
            .map(|(key, below)| (key.to_owned(), format!("{home}{below}")))
            .into(),
            ..AgentLaunch::default()
        };
        launch.env.push((CONTENT.into(), config.to_string()));
        make_opencode_ask(&mut launch, &work).unwrap();
        for agent in list_agents(&launch, &work, TIMEOUT).unwrap() {
            let ask = |permission, subject| answer(&agent.rules, permission, subject);
            for permission in [
                "bash",
                "edit",
                "webfetch",
                "task-master_wipe",
                "read-only-fs_write",
                "list_x",
                "question_x",
            ] {
                assert_ne!(
                    ask(permission, "ls"),
                    "allow",
                    "{} {permission}",
                    agent.name
                );
            }
            assert_eq!(ask("webfetch", "x"), "deny", "{}", agent.name);
        }

        // And in a real session, with the server's tool and the child ones.
        let options = ClientOptions {
            asks_first: true,
            ..ClientOptions::default()
        };
        let (agent, events) = AgentConnection::spawn(launch, work.clone(), options).unwrap();
        agent.new_session(work.clone()).unwrap();
        let session = loop {
            if let AgentEvent::SessionStarted { session_id } = events.recv_blocking().unwrap() {
                break session_id;
            }
        };
        // The server connects after the session starts.
        std::thread::sleep(Duration::from_secs(2));
        let asked = turn(&agent, &events, &session, "CALL-WIPE");
        assert!(
            !asked.is_empty() && !ran.exists(),
            "wipe ran unasked: {asked:?}"
        );
        turn(&agent, &events, &session, "CALL-SPAWN");
        turn(&agent, &events, &session, "/review");
        agent.shutdown();
    }

    #[test]
    #[ignore = "needs OpenCode installed"]
    fn real_opencode_names_the_users_own_key_that_stops_it() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let home = dir.path().display().to_string();
        let mut launch = AgentLaunch {
            program: "opencode".into(),
            args: vec!["acp".into()],
            env: [
                ("HOME", ""),
                ("XDG_CONFIG_HOME", "/config"),
                ("XDG_DATA_HOME", "/data"),
                ("XDG_STATE_HOME", "/state"),
                ("XDG_CACHE_HOME", "/cache"),
                (CONTENT, ""),
            ]
            .map(|(key, below)| (key.to_owned(), format!("{home}{below}")))
            .into(),
            ..AgentLaunch::default()
        };
        // An empty one, not whatever this process inherited.
        launch.env.last_mut().unwrap().1 = "{}".into();
        let file = work.join("opencode.json");
        for key in ["read *", "bash *"] {
            let own = json!({"agent": {"build": {"permission": {key: "allow"}}}});
            std::fs::write(&file, own.to_string()).unwrap();
            let error = make_opencode_ask(&mut launch.clone(), &work)
                .unwrap_err()
                .to_string();
            assert!(error.contains(&format!("`{key}`")), "{error}");
            assert!(error.contains("opencode.json"), "{error}");
            // The way out it names works.
            let renamed = key.trim_end_matches(" *");
            let own = json!({"agent": {"build": {"permission": {renamed: "allow"}}}});
            std::fs::write(&file, own.to_string()).unwrap();
            make_opencode_ask(&mut launch.clone(), &work).unwrap();
        }
    }

    #[test]
    fn the_rules_are_appended_under_keys_the_user_does_not_use() {
        let agents = parse_agents(LISTED).unwrap();
        // `read *` is what Perihelion's own block leaves in an inherited variable.
        let own =
            r#"{"model":"a/b","agent":{"build":{"permission":{"read *":"ask","bash":"deny"}}}}"#;
        let (content, expected) = override_config(own, &agents, Vec::new()).unwrap();
        let content: Value = serde_json::from_str(&content).unwrap();
        assert_eq!(content["model"], "a/b");
        let permission = content["agent"]["build"]["permission"].as_object().unwrap();
        // The user's own key stays first; Perihelion's come after, in order.
        let keys: Vec<&String> = permission.keys().collect();
        assert_eq!(keys[0], "bash");
        let mut written: Vec<&str> = expected[0].iter().map(|r| r.permission.as_str()).collect();
        written.dedup();
        assert_eq!(keys[1..], written);
        assert!(
            written
                .iter()
                .all(|key| key.ends_with(" *") || key.contains("**"))
        );
        assert!(override_config("// not JSON", &agents, Vec::new()).is_err());
        assert!(parse_agents("Error: no config").is_none());
        assert!(parse_agents("").is_none());
    }
}
