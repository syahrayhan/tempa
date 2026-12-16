//! Project scripts from `tempa.json`: the setup script that prepares a new
//! worktree and the Run button's script, each on its own terminal tab.

use super::*;
use tempa_engine::WorktreeScripts;

use crate::terminal_view::TerminalExited;

/// Tab name of the setup script's terminal.
const SETUP_TAB: &str = "Setup";
/// Tab name of the run script's terminal.
const RUN_TAB: &str = "Run";

impl Workspace {
    /// Reads the open thread's scripts and their environment off the UI
    /// thread. A broken `tempa.json` is reported once per thread opening.
    pub(super) fn load_scripts(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread = open.thread.clone();
        let revision = self.revision;
        cx.spawn(async move |this, cx| {
            let scripts = cx
                .background_spawn(async move { engine.worktree_scripts(&thread) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision != revision {
                    return;
                }
                let Some(open) = &mut this.open else { return };
                match scripts {
                    Ok(scripts) => {
                        let new_error = scripts.config_error.clone().filter(|error| {
                            open.scripts
                                .as_ref()
                                .is_none_or(|old| old.config_error.as_ref() != Some(error))
                        });
                        open.scripts = Some(scripts);
                        if let Some(error) = new_error {
                            this.notice = Some(error.into());
                        }
                        this.sync_browser(cx);
                    }
                    Err(error) => log::warn!("reading project scripts: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Variables for a shell started in `cwd`: the open thread's script
    /// environment when `cwd` is its working directory.
    pub(super) fn shell_env_for(&self, cwd: &std::path::Path) -> Vec<(String, String)> {
        self.open
            .as_ref()
            .filter(|open| open.workdir == cwd)
            .and_then(|open| open.scripts.as_ref())
            .map(|scripts| scripts.env.clone())
            .unwrap_or_default()
    }

    /// Whether the open thread's project has a run script.
    pub(super) fn has_run_script(&self) -> bool {
        self.open
            .as_ref()
            .and_then(|open| open.scripts.as_ref())
            .is_some_and(|scripts| scripts.run.is_some())
    }

    /// Whether the Run tab of the open thread's directory is running.
    pub(super) fn run_script_running(&self, cx: &App) -> bool {
        self.script_tab(RUN_TAB, cx)
            .and_then(|ix| self.terminals.get(&self.terminal_dir())?.get(ix))
            .is_some_and(|view| view.read(cx).is_alive())
    }

    /// Runs the setup script of a freshly created worktree thread on a
    /// "Setup" tab and shows the terminal. Does nothing without a script.
    pub(super) fn start_setup(
        &mut self,
        scripts: &WorktreeScripts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(error) = &scripts.config_error {
            self.notice = Some(error.clone().into());
        }
        let Some(setup) = scripts.setup.clone() else {
            return;
        };
        self.open_script_tab(SETUP_TAB, &setup, scripts.env.clone(), window, cx);
    }

    /// The Run button: starts the run script on the "Run" tab, or stops it
    /// with Ctrl-C when it is running.
    pub(super) fn toggle_run_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scripts) = self.open.as_ref().and_then(|open| open.scripts.clone()) else {
            return;
        };
        let Some(run) = scripts.run else {
            self.notice = Some(
                format!(
                    "Add a \"run\" script to {} first.",
                    tempa_engine::PROJECT_CONFIG_FILE
                )
                .into(),
            );
            cx.notify();
            return;
        };
        let cwd = self.terminal_dir();
        let starting = !self.run_script_running(cx);
        if starting {
            self.browser_run_started(cwd.clone());
        }
        if let Some(ix) = self.script_tab(RUN_TAB, cx)
            && let Some(view) = self
                .terminals
                .get(&cwd)
                .and_then(|tabs| tabs.get(ix))
                .cloned()
        {
            if view.read(cx).is_alive() {
                view.read(cx).interrupt();
            } else {
                view.update(cx, |view, cx| view.restart_shell(cx));
            }
            self.active_terminal.insert(cwd, ix);
            self.terminal_open = true;
            self.focus_terminal(window, cx);
            cx.notify();
            return;
        }
        self.open_script_tab(RUN_TAB, &run, scripts.env, window, cx);
    }

    /// The Run tab of the current directory, if Run was started there.
    pub(super) fn run_tab(&self, cx: &App) -> Option<Entity<TerminalView>> {
        let ix = self.script_tab(RUN_TAB, cx)?;
        self.terminals.get(&self.terminal_dir())?.get(ix).cloned()
    }

    /// Index of the tab named `label` in the current directory's terminals.
    fn script_tab(&self, label: &str, cx: &App) -> Option<usize> {
        let tabs = self.terminals.get(&self.terminal_dir())?;
        tabs.iter()
            .position(|view| view.read(cx).label().is_some_and(|tab| tab == label))
    }

    /// Opens a new tab running `script`, replacing a finished tab of the
    /// same name, and shows it.
    fn open_script_tab(
        &mut self,
        label: &'static str,
        script: &str,
        env: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self.terminal_dir();
        let existing = self.script_tab(label, cx);
        let view = cx.new(|cx| TerminalView::script(cwd.clone(), label, script, env, window, cx));
        // The Run/Stop button follows the script's state.
        cx.subscribe(&view, |_, _, _: &TerminalExited, cx| cx.notify())
            .detach();
        let tabs = self.terminals.entry(cwd.clone()).or_default();
        let ix = match existing.filter(|ix| *ix < tabs.len()) {
            Some(ix) => {
                tabs[ix] = view;
                ix
            }
            None => {
                tabs.push(view);
                tabs.len() - 1
            }
        };
        self.active_terminal.insert(cwd, ix);
        self.terminal_open = true;
        self.focus_terminal(window, cx);
        cx.notify();
    }
}
