//! OpenCode has no permission modes: its own configuration decides what it
//! asks about, and by default that is nearly nothing. Below Full access Tempa
//! starts it with each agent's own rules once more, every `allow` turned into
//! `ask`, through `OPENCODE_CONFIG_CONTENT`. No file is written, and a rule of
//! the user that asks or refuses stays as it was.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tempa_acp::AgentLaunch;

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

/// The agent's rules in their own order with nothing left that acts unasked.
/// The last matching rule wins in OpenCode, so the order keeps what they mean.
fn stricter(agent: &Agent) -> Vec<Rule> {
    // Tempa's ACP client never hears a subagent's question, so it would wait
    // for ever: a subagent is refused instead, and the main agent asks.
    let ask = if agent.subagent { "deny" } else { "ask" };
    let mut rules = Vec::new();
    for rule in &agent.rules {
        let allows = rule.action == "allow";
        let harmless = HARMLESS.contains(&rule.permission.as_str())
            // Reaching one named folder; what is done there still asks.
            || rule.permission == "external_directory" && rule.pattern != "*";
        let mut next = rule.clone();
        if allows && !harmless {
            next.action = ask.into();
        }
        rules.push(next);
        if allows && rule.permission == "*" && rule.pattern == "*" {
            rules.extend(HARMLESS.map(|permission| Rule {
                permission: permission.into(),
                pattern: "*".into(),
                action: "allow".into(),
            }));
        }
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
        "Tempa could not make OpenCode ask before it acts, so it was not started. Update OpenCode, \
         or pick Full access for this chat."
            .into(),
    )
}

/// The configuration that adds each agent's stricter rules after its own, and
/// what every agent's rules must then end with.
///
/// OpenCode merges objects key by key and keeps the place of a key it has, so
/// each rule gets a key of its own: its permission with `*`s added, which
/// matches the same names and is appended at the end.
fn override_config(existing: &str, agents: &[Agent]) -> Result<(String, Vec<Vec<Rule>>)> {
    let mut content: Value = serde_json::from_str(existing).map_err(|_| refused())?;
    let used: HashSet<&str> = agents
        .iter()
        .flat_map(|agent| agent.rules.iter().map(|rule| rule.permission.as_str()))
        .collect();
    let mut expected = Vec::new();
    for agent in agents {
        let root = object(&mut content)?;
        let all = object(root.entry("agent").or_insert(Value::Null))?;
        let own = object(all.entry(agent.name.clone()).or_insert(Value::Null))?;
        let permission = object(own.entry("permission").or_insert(Value::Null))?;
        let mut rules = stricter(agent);
        let mut stars = 1;
        for rule in &mut rules {
            rule.permission = loop {
                stars += 1;
                let key = format!("{}{}", rule.permission, "*".repeat(stars));
                if !used.contains(key.as_str()) && !permission.contains_key(&key) {
                    break key;
                }
            };
            let mut patterns = Map::new();
            patterns.insert(rule.pattern.clone(), Value::from(rule.action.clone()));
            permission.insert(rule.permission.clone(), Value::Object(patterns));
        }
        expected.push(rules);
    }
    Ok((content.to_string(), expected))
}

fn list_agents(launch: &AgentLaunch, workdir: &Path) -> Result<Vec<Agent>> {
    let args: Vec<String> = launch
        .args
        .iter()
        .take_while(|arg| *arg != "acp")
        .cloned()
        .chain(["agent".into(), "list".into()])
        .collect();
    let output =
        tempa_acp::launch_output(launch, &args, workdir, TIMEOUT).map_err(|_| refused())?;
    if !output.status.success() {
        return Err(refused());
    }
    parse_agents(&String::from_utf8_lossy(&output.stdout)).ok_or_else(refused)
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
    let existing = launch
        .env
        .iter()
        .rev()
        .find(|(key, _)| key == CONTENT)
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var(CONTENT).ok())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "{}".into());
    let (content, expected) = override_config(&existing, &list_agents(launch, workdir)?)?;
    launch.env.retain(|(key, _)| key != CONTENT);
    launch.env.push((CONTENT.into(), content));
    let after = list_agents(launch, workdir)?;
    let held = after.len() == expected.len()
        && after
            .iter()
            .zip(&expected)
            .all(|(agent, rules)| ends_in(&agent.rules, rules));
    if held { Ok(()) } else { Err(refused()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OpenCode's answer: the last rule whose permission and pattern match.
    /// Only `*` is a wildcard here, at the end or alone.
    fn answer<'a>(rules: &'a [Rule], permission: &str, subject: &str) -> &'a str {
        let like = |pattern: &str, text: &str| {
            let head = pattern.trim_end_matches('*');
            if head.len() < pattern.len() {
                text.starts_with(head)
            } else {
                text == pattern
            }
        };
        rules
            .iter()
            .rev()
            .find(|rule| like(&rule.permission, permission) && like(&rule.pattern, subject))
            .map_or("ask", |rule| &rule.action)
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
        let build = stricter(&agents[0]);
        for permission in ["bash", "edit", "some_mcp_tool", "external_directory"] {
            assert_eq!(answer(&build, permission, "ls"), "ask", "{permission}");
        }
        assert_eq!(answer(&build, "bash", "rm *"), "deny");
        assert_eq!(answer(&build, "webfetch", "x"), "deny");
        assert_eq!(answer(&build, "read", "a.rs"), "allow");
        let explore = stricter(&agents[1]);
        assert_eq!(answer(&explore, "bash", "ls"), "deny");
        assert_eq!(answer(&explore, "edit", "a"), "deny");
        assert_eq!(answer(&explore, "grep", "a"), "allow");
    }

    #[cfg(unix)]
    #[test]
    fn an_opencode_that_does_not_take_the_rules_is_not_started() {
        let dir = tempfile::tempdir().unwrap();
        // It lists the same rules whatever it is told.
        let listed =
            r#"printf 'build (primary)\n[{"permission":"*","action":"allow","pattern":"*"}]\n'"#;
        let mut launch = AgentLaunch {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), listed.into()],
            ..AgentLaunch::default()
        };
        let refused = make_opencode_ask(&mut launch, dir.path()).unwrap_err();
        assert!(refused.to_string().contains("was not started"));
    }

    /// Needs the real program: `cargo test -p tempa-engine real_opencode -- --ignored`.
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
        launch.env.push((
            CONTENT.into(),
            r#"{"permission":{"bash":{"rm *":"deny"},"webfetch":"deny"}}"#.into(),
        ));
        make_opencode_ask(&mut launch, &work).unwrap();
        for agent in list_agents(&launch, &work).unwrap() {
            let ask = |permission, subject| answer(&agent.rules, permission, subject);
            for permission in ["bash", "edit", "webfetch"] {
                assert_ne!(
                    ask(permission, "ls"),
                    "allow",
                    "{} {permission}",
                    agent.name
                );
            }
            assert_eq!(ask("webfetch", "x"), "deny", "{}", agent.name);
        }
    }

    #[test]
    fn the_rules_are_appended_under_keys_the_user_does_not_use() {
        let agents = parse_agents(LISTED).unwrap();
        let own = r#"{"model":"a/b","agent":{"build":{"permission":{"bash":"deny"}}}}"#;
        let (content, expected) = override_config(own, &agents).unwrap();
        let content: Value = serde_json::from_str(&content).unwrap();
        assert_eq!(content["model"], "a/b");
        let permission = content["agent"]["build"]["permission"].as_object().unwrap();
        // The user's own key stays first; Tempa's come after, in order.
        let keys: Vec<&String> = permission.keys().collect();
        assert_eq!(keys[0], "bash");
        let written: Vec<&str> = expected[0].iter().map(|r| r.permission.as_str()).collect();
        assert_eq!(keys[1..], written);
        assert!(written.iter().all(|key| key.ends_with("**")));
        assert!(override_config("// not JSON", &agents).is_err());
        assert!(parse_agents("Error: no config").is_none());
        assert!(parse_agents("").is_none());
    }
}
