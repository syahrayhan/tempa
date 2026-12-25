//! Project scripts from `perihelion.json`: the setup script that prepares a new
//! worktree and the Run button's script, each on its own terminal tab.

use super::*;
use perihelion_engine::WorktreeScripts;

use crate::terminal_view::TerminalExited;

/// Tab name of the setup script's terminal.
const SETUP_TAB: &str = "Setup";
/// Tab name of the run script's terminal.
const RUN_TAB: &str = "Run";

impl Workspace {
    /// Reads the open thread's scripts and their environment off the UI
    /// thread. A broken `perihelion.json` is reported once per thread opening.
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
        if !scripts.trusted {
            // The card above the composer asks first; allowing runs it.
            if let Some(open) = &self.open {
                self.setup_waiting.insert(open.thread.id.clone());
            }
            cx.notify();
            return;
        }
        self.open_script_tab(SETUP_TAB, &setup, scripts.env.clone(), window, cx);
    }

    /// [`Self::start_setup`] for a chat that is not on screen.
    pub(super) fn start_setup_in(
        &mut self,
        thread_id: &ThreadId,
        workdir: PathBuf,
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
        if !scripts.trusted {
            self.setup_waiting.insert(thread_id.clone());
            return;
        }
        let env = scripts.env.clone();
        let cwd = workdir.clone();
        let view = cx.new(|cx| TerminalView::script(cwd, SETUP_TAB, &setup, env, window, cx));
        cx.subscribe(&view, |_, _, _: &TerminalExited, cx| cx.notify())
            .detach();
        self.terminals.entry(workdir).or_default().push(view);
    }

    /// Allows the open project's `perihelion.json` scripts to run by themselves,
    /// and runs a setup script that was waiting for it.
    pub(super) fn allow_project_scripts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((project_id, thread_id, mut scripts)) = self.open.as_ref().and_then(|open| {
            Some((
                open.thread.project_id.clone(),
                open.thread.id.clone(),
                open.scripts.clone()?,
            ))
        }) else {
            return;
        };
        if let Err(error) = self
            .engine
            .trust_project_scripts(&project_id, &scripts.fingerprint)
        {
            self.fail("Couldn't allow the scripts", error);
            cx.notify();
            return;
        }
        scripts.trusted = true;
        if let Some(open) = &mut self.open {
            open.scripts = Some(scripts.clone());
        }
        if self.setup_waiting.remove(&thread_id) {
            self.start_setup(&scripts, window, cx);
        }
        cx.notify();
    }

    /// The card above the composer when the open project's `perihelion.json` has
    /// a setup or check script the user has not allowed yet.
    pub(super) fn render_script_trust(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let scripts = open.scripts.as_ref()?;
        if scripts.trusted
            || !scripts.runs_by_itself()
            || self.scripts_put_off.contains(&open.thread.project_id)
        {
            return None;
        }
        let palette = theme::palette(cx);
        let listed = listed_scripts(scripts);
        // Allowing a layout is allowing these exact strings, so they show whole.
        let listed = if scripts.layout.is_some() {
            div()
                .id("scripts-listed")
                .max_h(px(160.))
                .overflow_y_scroll()
                .child(v_flex().children(listed))
                .into_any_element()
        } else {
            div()
                .truncate()
                .child(listed.join("  ·  "))
                .into_any_element()
        };
        let title = format!(
            "{} wants to run scripts by itself. Allow them?",
            scripts.file
        );
        Some(
            h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .text_xs()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(palette.warning.opacity(0.35))
                .bg(palette.warning_surface)
                .child(
                    Icon::new(IconName::ShieldCheck)
                        .xsmall()
                        .text_color(palette.warning),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(title))
                        .child(div().text_color(palette.text_secondary).child(listed)),
                )
                .child(
                    Button::new("scripts-allow")
                        .ghost()
                        .xsmall()
                        .label("Allow")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.allow_project_scripts(window, cx)
                        })),
                )
                .child(
                    Button::new("scripts-later")
                        .ghost()
                        .xsmall()
                        .label("Not now")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(open) = &this.open {
                                this.scripts_put_off.insert(open.thread.project_id.clone());
                            }
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// The Run button: starts the run script on the "Run" tab, or stops it
    /// with Ctrl-C when it is running.
    pub(super) fn toggle_run_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scripts) = self.open.as_ref().and_then(|open| open.scripts.clone()) else {
            return;
        };
        let Some(run) = scripts.run else {
            self.notice = Some(format!("Add a \"run\" script to {} first.", scripts.file).into());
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
            self.show_terminal(window, cx);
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
    pub(super) fn open_script_tab(
        &mut self,
        label: &'static str,
        script: &str,
        env: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self.terminal_dir();
        if self.held_by_cleanup(&cwd, cx) {
            return;
        }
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
        self.show_terminal(window, cx);
        cx.notify();
    }
}

/// What the card asks to allow, one `name: command` each.
fn listed_scripts(scripts: &WorktreeScripts) -> Vec<String> {
    let layout = scripts.layout.as_ref();
    [
        ("setup", scripts.setup.as_deref()),
        ("check", scripts.check.as_deref()),
        (
            "worktreeLayout create",
            layout.and_then(|l| l.create.as_deref()),
        ),
        (
            "worktreeLayout remove",
            layout.and_then(|l| l.remove.as_deref()),
        ),
    ]
    .into_iter()
    .filter_map(|(name, script)| Some(format!("{name}: {}", script?)))
    .collect()
}
