//! `perihelion triage`, as `t3 triage`: an agent's own command line in this
//! terminal, started on the triage playbook. It opens neither the database nor
//! the Keychain, so it works while the app is closed or will not start.

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::Path;
use std::process::Command;

use perihelion_engine::{
    ManagedPolicy, POLICY_PATH, TRIAGE_AGENTS, TriageAgent, triage_prompt, write_terminal_playbook,
};

/// The installed agents the policy allows, or the one `asked` for alone.
fn offered(
    asked: Option<&str>,
    installed: &dyn Fn(&TriageAgent) -> bool,
    policy: Option<&ManagedPolicy>,
) -> Result<Vec<&'static TriageAgent>, String> {
    let allowed =
        |agent: &TriageAgent| policy.is_none_or(|policy| policy.allows_provider(agent.provider));
    let refused = || {
        let organization = policy.map_or("Your administrator", ManagedPolicy::organization);
        format!("{organization}'s policy does not allow this agent.")
    };
    if let Some(id) = asked {
        let agent = TRIAGE_AGENTS
            .iter()
            .find(|agent| agent.id == id)
            .ok_or("--agent is claude, codex or antigravity.")?;
        if !allowed(agent) {
            return Err(refused());
        }
        if !installed(agent) {
            return Err(format!(
                "`{}` is not installed or was not found on PATH.",
                agent.command
            ));
        }
        return Ok(vec![agent]);
    }
    let found: Vec<_> = TRIAGE_AGENTS.iter().filter(|a| installed(a)).collect();
    let usable: Vec<_> = found.iter().copied().filter(|a| allowed(a)).collect();
    if usable.is_empty() && !found.is_empty() {
        return Err(refused());
    }
    Ok(usable)
}

/// Asks which agent, until one is named or the input ends.
fn pick(agents: &[&'static TriageAgent]) -> Option<&'static TriageAgent> {
    let mut lines = std::io::stdin().lock().lines();
    loop {
        println!("Run triage with:");
        for (index, agent) in agents.iter().enumerate() {
            println!("  [{}] {}", index + 1, agent.label);
        }
        print!("> ");
        let _ = std::io::stdout().flush();
        let answer = lines.next()?.ok()?;
        if let Some(agent) = named(agents, &answer) {
            return Some(agent);
        }
    }
}

/// The agent the answer numbers or names.
fn named(agents: &[&'static TriageAgent], answer: &str) -> Option<&'static TriageAgent> {
    let answer = answer.trim();
    agents.iter().enumerate().find_map(|(index, agent)| {
        ((index + 1).to_string() == answer || agent.id.eq_ignore_ascii_case(answer))
            .then_some(*agent)
    })
}

/// Writes the playbook and becomes the agent. Returns only when it could not.
pub(crate) fn run(
    data_dir: &Path,
    asked: Option<&str>,
    model: Option<&str>,
) -> Result<i32, String> {
    let policy = ManagedPolicy::load(Path::new(POLICY_PATH), 0).map_err(|e| e.to_string())?;
    let playbook = write_terminal_playbook(
        data_dir,
        env!("CARGO_PKG_VERSION"),
        env!("PERIHELION_SOURCE_REV"),
        env!("CARGO_PKG_REPOSITORY"),
    )
    .map_err(|e| format!("Couldn't write the triage playbook: {e}"))?;
    let installed = |agent: &TriageAgent| perihelion_acp::resolve_program(agent.command).is_some();
    let agents = offered(asked, &installed, policy.as_ref())?;
    let written = format!(
        "The triage playbook was written to:\n  {}",
        playbook.display()
    );
    let agent = match agents[..] {
        [] => {
            println!(
                "No supported agent CLI (claude, codex, agy) was found on this machine.\n\n\
                 {written}\n\nPaste it into any coding agent to run triage by hand."
            );
            return Ok(0);
        }
        [only] => only,
        _ if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() => {
            match pick(&agents) {
                Some(agent) => agent,
                None => {
                    println!("\nNo agent started.");
                    return Ok(0);
                }
            }
        }
        _ => {
            let commands: Vec<String> = agents
                .iter()
                .map(|agent| format!("  perihelion triage --agent {}", agent.id))
                .collect();
            return Err(format!(
                "Several agent CLIs are installed and this is not an interactive terminal. Run one \
                 of:\n{}\n\n{written}",
                commands.join("\n")
            ));
        }
    };
    let program = perihelion_acp::resolve_program(agent.command)
        // It starts in another folder, where a relative `PATH` entry would not hold.
        .and_then(|path| std::path::absolute(path).ok())
        .ok_or_else(|| format!("`{}` was not found on PATH.", agent.command))?;
    let mut command = Command::new(program);
    if let Some(model) = model {
        command.args(["--model", model]);
    }
    command
        .args(agent.prompt_args)
        .arg(triage_prompt(&playbook))
        .current_dir(playbook.parent().unwrap_or(data_dir));
    println!("Starting {}. It will ask what went wrong.\n", agent.label);
    // The agent takes this process's place: the terminal, its signals and the exit code.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        Err(format!(
            "Could not start `{}`: {}.",
            agent.command,
            command.exec()
        ))
    }
    #[cfg(not(unix))]
    command
        .status()
        .map(|status| status.code().unwrap_or(1))
        .map_err(|error| format!("Could not start `{}`: {error}.", agent.command))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_is_one_that_is_installed_or_the_one_asked_for() {
        let has = |agent: &TriageAgent| agent.id != "claude";
        let ids = |asked| {
            offered(asked, &has, None).map(|found| found.iter().map(|a| a.id).collect::<Vec<_>>())
        };
        assert_eq!(ids(None), Ok(vec!["codex", "antigravity"]));
        assert_eq!(ids(Some("codex")), Ok(vec!["codex"]));
        assert!(ids(Some("claude")).unwrap_err().contains("`claude`"));
        assert!(ids(Some("cursor")).is_err());
        let both = offered(None, &has, None).unwrap();
        assert_eq!(named(&both, " 2 ").map(|a| a.id), Some("antigravity"));
        assert_eq!(named(&both, "Codex").map(|a| a.id), Some("codex"));
        assert_eq!(named(&both, "3"), None);
    }
}
