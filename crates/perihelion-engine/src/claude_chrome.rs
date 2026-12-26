//! Claude in Chrome for new Claude chats, turned on as T3 Code does it: with
//! `CLAUDE_CODE_ENABLE_CFC=1`, which the adapter hands on to Claude Code.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use perihelion_acp::AgentLaunch;
use perihelion_core::ThreadId;

use crate::Engine;

const VAR: &str = "CLAUDE_CODE_ENABLE_CFC";
/// The adapter that starts Claude Code; no other agent reads the variable.
const ADAPTER: &str = "@agentclientprotocol/claude-agent-acp";
/// The Chrome Web Store id of Claude in Chrome.
const EXTENSION: &str = "fcoeoabgfenejglbffodgkkbkcdhcgfn";
/// How long a start waits for the look through the browsers, as in T3 Code: a
/// macOS privacy prompt can hold it until the user answers.
const LOOK_WAIT: Duration = Duration::from_millis(250);

/// A look through the browsers that no start has had the answer of yet.
pub(crate) type Look = Mutex<Option<Receiver<bool>>>;

/// What `look` finds, if it does within `wait`. A late answer is for the next
/// caller, and no second look starts while one is out.
fn answer_within(
    pending: &Look,
    wait: Duration,
    look: impl FnOnce() -> bool + Send + 'static,
) -> bool {
    let mut pending = pending.lock().unwrap_or_else(PoisonError::into_inner);
    let answer = pending.take().unwrap_or_else(|| {
        let (send, receive) = sync_channel(1);
        std::thread::spawn(move || {
            let _ = send.send(look());
        });
        receive
    });
    match answer.recv_timeout(wait) {
        Ok(found) => found,
        Err(RecvTimeoutError::Timeout) => {
            *pending = Some(answer);
            false
        }
        Err(RecvTimeoutError::Disconnected) => false,
    }
}

impl Engine {
    /// Turns Claude in Chrome on for the session `launch` starts for `chat`,
    /// unless agents may not use a browser there, the launch already says
    /// something about Chrome, it does not sign in to Claude, or no browser
    /// here has the extension. `var` reads Perihelion's own environment.
    pub(crate) fn offer_claude_in_chrome(
        &self,
        chat: &ThreadId,
        launch: &mut AgentLaunch,
        var: &dyn Fn(&str) -> Option<String>,
    ) {
        let installed = |folders: Vec<PathBuf>| {
            answer_within(&self.inner.chrome_look, LOOK_WAIT, move || {
                has_extension(&folders)
            })
        };
        if matches!(self.agent_browser_access(chat), Ok(true)) && wanted(launch, var, &installed) {
            launch.env.push((VAR.to_owned(), "1".to_owned()));
        }
    }
}

fn wanted(
    launch: &AgentLaunch,
    var: &dyn Fn(&str) -> Option<String>,
    installed: &dyn Fn(Vec<PathBuf>) -> bool,
) -> bool {
    let says_chrome = |text: &str| {
        let text = text.to_ascii_lowercase();
        text.contains("chrome") || text.contains("cfc")
    };
    if !launch.args.iter().any(|arg| arg == ADAPTER)
        || launch.args.iter().any(|arg| says_chrome(arg))
        || launch.env.iter().any(|(name, _)| says_chrome(name))
    {
        return false;
    }
    // What the agent will see under `name`.
    let seen = |name: &str| {
        let set = launch.env.iter().find(|(key, _)| key == name);
        set.map(|(_, value)| value.clone()).or_else(|| {
            let kept = !launch.env_remove.iter().any(|removed| removed == name);
            var(name).filter(|_| kept)
        })
    };
    // An API key, a setup token or another backend is not a Claude sign-in.
    let signs_in_otherwise = perihelion_acp::named_account_denied("claude-code")
        .filter(|name| {
            ["ANTHROPIC_", "CLAUDE_CODE_", "AWS_"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
        .any(|name| seen(name).is_some_and(|value| !value.is_empty()));
    if signs_in_otherwise || seen(VAR).is_some() {
        return false;
    }
    let Some(home) = var("HOME").or_else(|| var("USERPROFILE")) else {
        return false;
    };
    let home = PathBuf::from(home);
    let config = match seen("CLAUDE_CONFIG_DIR").filter(|dir| !dir.trim().is_empty()) {
        Some(folder) => PathBuf::from(folder.trim()).join(".claude.json"),
        None => home.join(".claude.json"),
    };
    installed(browser_folders(&home, var)) && enabled_by_default(&config)
}

/// Claude Code's "Enabled by default" in `/chrome`: off once the user turned it
/// off there. A file that cannot be read counts as off.
fn enabled_by_default(config: &Path) -> bool {
    match std::fs::read(config) {
        Ok(text) => serde_json::from_slice::<serde_json::Value>(&text)
            .is_ok_and(|json| json["claudeInChromeDefaultEnabled"] != false),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The user data folders of the Chromium browsers Claude Code connects to.
fn browser_folders(home: &Path, var: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let under = |base: PathBuf, folders: &[&str]| -> Vec<PathBuf> {
        folders.iter().map(|folder| base.join(folder)).collect()
    };
    if cfg!(target_os = "macos") {
        under(
            home.join("Library/Application Support"),
            &[
                "Google/Chrome",
                "Google/Chrome Beta",
                "Google/Chrome Canary",
                "Chromium",
                "Microsoft Edge",
                "BraveSoftware/Brave-Browser",
                "Arc/User Data",
                "Vivaldi",
                "com.operasoftware.Opera",
            ],
        )
    } else if cfg!(windows) {
        let local = var("LOCALAPPDATA").map_or_else(|| home.join("AppData/Local"), PathBuf::from);
        let roaming = var("APPDATA").map_or_else(|| home.join("AppData/Roaming"), PathBuf::from);
        let mut folders = under(
            local,
            &[
                "Google/Chrome/User Data",
                "Google/Chrome Beta/User Data",
                "Google/Chrome SxS/User Data",
                "Chromium/User Data",
                "Microsoft/Edge/User Data",
                "BraveSoftware/Brave-Browser/User Data",
                "Vivaldi/User Data",
            ],
        );
        folders.push(roaming.join("Opera Software/Opera Stable"));
        folders
    } else {
        let config = var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        under(
            config,
            &[
                "google-chrome",
                "google-chrome-beta",
                "google-chrome-unstable",
                "chromium",
                "microsoft-edge",
                "BraveSoftware/Brave-Browser",
                "vivaldi",
                "opera",
            ],
        )
    }
}

/// Reads folder names only: which profiles there are, and whether one holds the
/// extension's folder. Nothing inside a profile is opened.
fn has_extension(folders: &[PathBuf]) -> bool {
    let holds = |profile: &Path| profile.join("Extensions").join(EXTENSION).exists();
    let is_profile = |name: &str| {
        name == "Default"
            || name
                .strip_prefix("Profile ")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    folders.iter().any(|root| {
        let Ok(entries) = std::fs::read_dir(root) else {
            return false;
        };
        // Opera keeps its one profile in the data folder itself.
        holds(root)
            || entries.flatten().any(|entry| {
                entry.file_name().to_str().is_some_and(is_profile) && holds(&entry.path())
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A home folder whose Chrome has the extension in "Profile 2".
    fn home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().to_str().unwrap().to_owned();
        let var = |name: &str| (name == "HOME").then(|| path.clone());
        let chrome = browser_folders(home.path(), &var).remove(0);
        std::fs::create_dir_all(chrome.join("Profile 2/Extensions").join(EXTENSION)).unwrap();
        home
    }

    fn claude() -> AgentLaunch {
        perihelion_acp::presets()
            .into_iter()
            .find(|p| p.id == "claude-code")
            .unwrap()
            .launch
    }

    fn found(launch: &AgentLaunch, var: &dyn Fn(&str) -> Option<String>) -> bool {
        wanted(launch, var, &|folders| has_extension(&folders))
    }

    #[test]
    fn a_look_that_takes_too_long_answers_the_next_start() {
        let pending = Look::default();
        let (release, held) = sync_channel::<()>(1);
        let slow = move || held.recv().is_ok();
        assert!(!answer_within(&pending, Duration::from_millis(10), slow));
        // Still out: no second look.
        let again = || panic!("a second look started");
        assert!(!answer_within(&pending, Duration::from_millis(10), again));
        release.send(()).unwrap();
        assert!(answer_within(&pending, Duration::from_secs(30), again));
        assert!(pending.lock().unwrap().is_none());
    }

    #[test]
    fn chrome_is_on_only_for_a_claude_sign_in_that_says_nothing_about_it() {
        let home = home();
        let path = home.path().to_str().unwrap().to_owned();
        let here = |name: &str| (name == "HOME").then(|| path.clone());
        assert!(found(&claude(), &here));
        let empty = tempfile::tempdir().unwrap();
        let nowhere = empty.path().to_str().unwrap().to_owned();
        assert!(!found(&claude(), &|name| (name == "HOME").then(|| nowhere.clone())));

        let with_env = |name: &str| {
            let mut launch = claude();
            launch.env.push((name.into(), "x".into()));
            launch
        };
        for name in [VAR, "ANTHROPIC_API_KEY", "CLAUDE_CODE_USE_BEDROCK"] {
            assert!(!found(&with_env(name), &here), "{name}");
            let inherited = |asked: &str| match asked {
                _ if asked == name => Some("0".to_owned()),
                _ => here(asked),
            };
            assert!(!found(&claude(), &inherited), "inherited {name}");
            // An account's launch drops the inherited one.
            let mut account = claude();
            account.env_remove.push(name.into());
            assert!(found(&account, &inherited), "removed {name}");
        }
        for arg in ["--no-chrome", "--chrome"] {
            let mut launch = claude();
            launch.args.push(arg.into());
            assert!(!found(&launch, &here), "{arg}");
        }
        let mut other = claude();
        other.args.clear();
        assert!(!found(&other, &here));

        std::fs::write(
            home.path().join(".claude.json"),
            r#"{"claudeInChromeDefaultEnabled":false}"#,
        )
        .unwrap();
        assert!(!found(&claude(), &here));
    }

    #[test]
    fn agent_browser_access_off_keeps_chrome_off() {
        let home = home();
        let path = home.path().to_str().unwrap().to_owned();
        let here = |name: &str| (name == "HOME").then(|| path.clone());
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let chat = ThreadId::generate();
        let added = |engine: &Engine| {
            let mut launch = claude();
            engine.offer_claude_in_chrome(&chat, &mut launch, &here);
            launch.env.contains(&(VAR.to_owned(), "1".to_owned()))
        };
        assert!(added(&engine));
        engine
            .update_settings(|s| s.agent_browser_access = false)
            .unwrap();
        assert!(!added(&engine));
    }
}
