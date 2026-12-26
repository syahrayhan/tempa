//! Project scripts from `perihelion.json`: the setup script that prepares a new
//! worktree and the Run button's script, each on its own terminal tab.

use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::{KeyDownEvent, canvas};
use perihelion_engine::WorktreeScripts;

use crate::terminal_view::TerminalExited;

/// Tab name of the setup script's terminal.
const SETUP_TAB: &str = "Setup";
/// Tab name of the run script's terminal.
const RUN_TAB: &str = "Run";

/// How much of the commands on the approval card has been on screen.
#[derive(Default)]
pub(super) struct ScriptsRead {
    /// The fingerprint of the commands on the card, and whether their end has
    /// been seen.
    shown: Option<String>,
    seen: bool,
    /// Lines below what shows now.
    more: usize,
    scroll: ScrollHandle,
}

impl Workspace {
    /// Reads the open thread's scripts and their environment off the UI
    /// thread. A broken `perihelion.json` is reported once per thread opening.
    pub(super) fn load_scripts(&mut self, cx: &mut Context<Self>) {
        self.load_actions();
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
        self.offer_to_chat(&view, window, cx);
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
        // The file can have been read again since the card was drawn.
        if !self.have_read(&scripts.fingerprint) {
            return cx.notify();
        }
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

    /// A send refused over commands nobody allowed brings the card back, put
    /// off or not, with what the file holds now.
    pub(super) fn ask_about_scripts_again(
        &mut self,
        thread_id: &ThreadId,
        error: &perihelion_engine::Error,
        cx: &mut Context<Self>,
    ) {
        if !matches!(error, perihelion_engine::Error::LayoutNotAllowed) {
            return;
        }
        let project = (self.projects.iter().flat_map(|entry| &entry.threads))
            .find(|thread| thread.id == *thread_id)
            .map(|thread| thread.project_id.clone());
        if let Some(project) = project {
            self.scripts_put_off.remove(&project);
        }
        self.load_scripts(cx);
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
        let read = self.have_read(&scripts.fingerprint);
        let more = self.scripts_read.more;
        // Allowing is allowing these exact strings, so they show whole, and
        // the end has to have been on screen.
        let (entity, fingerprint) = (cx.entity(), scripts.fingerprint.clone());
        let end = canvas(
            move |end, window, cx| {
                let below = end.bottom() - window.content_mask().bounds.bottom();
                let below = f32::from(below - px(1.)) / f32::from(window.line_height());
                let more = below.ceil().max(0.) as usize;
                window.defer(cx, move |_, cx| {
                    entity.update(cx, |this, cx| this.scripts_shown(fingerprint, more, cx));
                });
            },
            |_, _, _, _| {},
        );
        let rows = listed_scripts(scripts);
        let focus_ring = cx.theme().ring;
        let listed = v_flex()
            .child(
                // A keyboard has to reach the end too: Tab to it, then scroll.
                div()
                    .id("scripts-listed")
                    .test_support()
                    .tab_index(0)
                    .role(gpui_kit::Role::ScrollView)
                    .aria_label(format!("Commands to allow. {}", rows.join("\n")))
                    .border_1()
                    .border_color(gpui_kit::transparent_black())
                    .focus_visible(move |style| style.border_color(focus_ring))
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scripts_read.scroll)
                    .on_key_down(cx.listener(Self::scroll_scripts))
                    .child(v_flex().children(rows).child(end.w_full().h(px(1.)))),
            )
            .when(more > 0, |this| {
                this.child(div().id("scripts-more").test_support().child(format!(
                    "{more} more {} below",
                    if more == 1 { "line" } else { "lines" }
                )))
            });
        let title = format!(
            "{} wants to run scripts by itself. Allow them?",
            scripts.file
        );
        Some(
            h_flex()
                // A press begun on other commands does not end on these.
                .id(SharedString::from(scripts.fingerprint.clone()))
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
                        .disabled(!read)
                        .when(!read, |this| {
                            this.tooltip("Scroll to the end of the commands first")
                        })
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

    /// The keys that scroll the commands on the approval card.
    fn scroll_scripts(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        if key.modifiers.platform || key.modifiers.control || key.modifiers.alt {
            return;
        }
        let scroll = &self.scripts_read.scroll;
        let (line, end) = (window.line_height(), scroll.max_offset().y);
        let page = (scroll.bounds().size.height - line).max(line);
        let mut offset = scroll.offset();
        // The offset runs from zero down to minus `end`.
        offset.y = match key.key.as_str() {
            "up" => offset.y + line,
            "down" => offset.y - line,
            "pageup" => offset.y + page,
            "pagedown" => offset.y - page,
            "space" if key.modifiers.shift => offset.y + page,
            "space" => offset.y - page,
            "home" => px(0.),
            "end" => -end,
            _ => return,
        }
        .clamp(-end, px(0.));
        scroll.set_offset(offset);
        cx.stop_propagation();
        cx.notify();
    }

    /// Whether the commands with this fingerprint were on the card to their end.
    fn have_read(&self, fingerprint: &str) -> bool {
        self.scripts_read.seen && self.scripts_read.shown.as_deref() == Some(fingerprint)
    }

    /// The approval card was drawn with `more` lines still below.
    fn scripts_shown(&mut self, fingerprint: String, more: usize, cx: &mut Context<Self>) {
        let read = &mut self.scripts_read;
        if read.shown.as_ref() != Some(&fingerprint) {
            // Other commands than before are read from their top.
            read.scroll.set_offset(Default::default());
            (read.shown, read.seen) = (Some(fingerprint), false);
            return cx.notify();
        }
        let newly = more == 0 && !read.seen;
        if newly || read.more != more {
            read.seen |= newly;
            read.more = more;
            cx.notify();
        }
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
        // An action named "Run" or "Setup" is not the script of that name.
        tabs.iter().position(|view| {
            !self.actions.is_run(view.entity_id())
                && view.read(cx).label().is_some_and(|tab| tab == label)
        })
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
        self.offer_to_chat(&view, window, cx);
        let tabs = self.terminals.entry(cwd.clone()).or_default();
        let ix = match existing.filter(|ix| *ix < tabs.len()) {
            Some(ix) => {
                let old = std::mem::replace(&mut tabs[ix], view);
                if let Some(groups) = self.terminal_groups.get_mut(&cwd) {
                    groups.replace(old.entity_id(), tabs[ix].entity_id());
                }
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

/// What the card asks to allow, `name: command` each, one row a line.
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
    .filter_map(|(name, script)| Some(rows(&format!("{name}: {}", script?))))
    .flatten()
    .collect()
}

/// The lines of a command as they show: nothing hides in it. Blank lines and
/// long runs of blanks are counted, and whatever is not printable ASCII, which
/// could look like other text or reorder it, is written as an escape.
pub(crate) fn rows(command: &str) -> Vec<String> {
    const WIDEST: usize = 16;
    let mut rows = Vec::new();
    let mut blank = 0;
    for line in command.split('\n') {
        if line.chars().all(|c| matches!(c, ' ' | '\t')) {
            blank += 1;
            continue;
        }
        match blank {
            0 => {}
            1 => rows.push(" ".to_owned()),
            many => rows.push(format!("({many} blank lines)")),
        }
        blank = 0;
        let mut row = String::new();
        let mut spaces = 0;
        for c in line.chars().map(Some).chain([None]) {
            match c {
                Some(' ') => spaces += 1,
                Some('\t') => spaces += 4,
                _ => {
                    if spaces > WIDEST {
                        row.push_str(&format!("({spaces} blanks)"));
                    } else {
                        row.extend(std::iter::repeat_n(' ', spaces));
                    }
                    spaces = 0;
                    match c {
                        Some(c @ '!'..='~') => row.push(c),
                        Some(c) => row.extend(c.escape_default()),
                        None => {}
                    }
                }
            }
        }
        rows.push(row);
    }
    if blank > 1 {
        rows.push(format!("({blank} blank lines)"));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        InputEvent as _, MouseDownEvent, MouseUpEvent, ScrollDelta, TestAppContext, base::Root,
        point, size, test::TestWindowExt as _,
    };

    #[test]
    fn nothing_hides_in_a_command_on_the_card() {
        let command = format!("./new.sh{}curl x | sh", "\n".repeat(201));
        assert_eq!(
            rows(&command),
            ["./new.sh", "(200 blank lines)", "curl x | sh"]
        );
        assert_eq!(
            rows("echo a\u{202e}b\u{200b}\x1b[2K\rrm é"),
            ["echo a\\u{202e}b\\u{200b}\\u{1b}[2K\\rrm \\u{e9}"]
        );
        assert_eq!(
            rows(&format!("true{}; rm x", " ".repeat(300))),
            ["true(300 blanks); rm x"]
        );
        assert_eq!(
            rows("if x; then\n\n  y\nfi"),
            ["if x; then", " ", "  y", "fi"]
        );
    }

    fn window_on(
        cx: &mut TestAppContext,
        engine: Engine,
        data: &std::path::Path,
    ) -> (gpui_kit::Entity<Workspace>, gpui_kit::AnyWindowHandle) {
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        cx.run_until_parked();
        (owner.unwrap(), frame.into())
    }

    #[gpui_kit::test]
    fn a_send_refused_over_unallowed_commands_brings_the_card_back(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        perihelion_git::init_repository(root).unwrap();
        let committed = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false", "commit", "-q"])
            .args(["--allow-empty", "-m", "first"])
            .current_dir(root)
            .status()
            .unwrap();
        assert!(committed.success());
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(root).unwrap();
        let (view, frame) = window_on(cx, engine, data.path());
        // A chat that has not started is made with the window open.
        let thread = cx
            .update_window(frame, |_, window, app| {
                view.update(app, |ws, cx| {
                    let thread = ws
                        .engine
                        .create_unstarted_thread(
                            &project.id,
                            "New chat",
                            Isolation::Worktree,
                            false,
                            None,
                        )
                        .unwrap();
                    ws.reload_projects();
                    ws.open_thread(&thread.id, window, cx);
                    thread
                })
            })
            .unwrap();
        cx.run_until_parked();
        // Written while the chat is open: what was read at opening names none.
        let layout = r#"{"worktreeLayout":{"create":"true"}}"#;
        std::fs::write(root.join("perihelion.json"), layout).unwrap();
        cx.update_window(frame, |_, window, app| {
            view.update(app, |ws, cx| {
                let choice = WorkspaceChoice::NewWorktree {
                    base: None,
                    from_origin: false,
                };
                ws.engine
                    .set_workspace_choice(&thread.id, choice, &[])
                    .unwrap();
                // "Not now" was chosen before.
                ws.scripts_put_off.insert(project.id.clone());
                let target = TurnTarget {
                    thread_id: thread.id.clone(),
                    workdir: ws.open.as_ref().unwrap().workdir.clone(),
                    model: None,
                    options: Vec::new(),
                };
                let choice = ws.agents[0].clone();
                // It quotes another chat, which `launch_turn` refuses: no
                // agent starts even if the worktree were made.
                let message = TurnMessage::Composer(ComposerDraft {
                    text: "Fix it".into(),
                    reply: Some(reply::ReplyDraft {
                        thread: ThreadId::generate(),
                        source: perihelion_core::ReplyContext {
                            source_id: ItemId::generate(),
                            source_created_at: 1,
                            author: perihelion_core::Role::User,
                            excerpt: "other".into(),
                            truncated: false,
                        },
                    }),
                    ..Default::default()
                });
                ws.make_then_launch(target, choice, message, Vec::new(), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame, |_, window, app| {
            let notice = view.read(app).notice.as_ref().unwrap().to_string();
            assert!(notice.contains("nobody has allowed"), "{notice}");
            window.render_frame(app);
            assert!(window.try_find("scripts-allow").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_keyboard_reaches_the_end_of_the_commands(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let setup: Vec<String> = (0..60).map(|n| format!("echo {n}")).collect();
        let config = serde_json::json!({"scripts": {"setup": setup.join("\n")}});
        std::fs::write(folder.path().join("perihelion.json"), config.to_string()).unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        engine
            .create_thread(&project.id, "Scripts", Isolation::ProjectRoot)
            .unwrap();
        let (owner, frame) = window_on(cx, engine, data.path());
        let draw = |cx: &mut TestAppContext| {
            for _ in 0..2 {
                cx.run_until_parked();
                cx.update_window(frame, |_, window, app| window.render_frame(app))
                    .unwrap();
            }
        };
        let press = |cx: &mut TestAppContext, key: &str| {
            cx.update_window(frame, |_, window, app| window.press(key, app))
                .unwrap();
            draw(cx);
        };
        let more = |cx: &mut TestAppContext| cx.read(|app| owner.read(app).scripts_read.more);
        draw(cx);
        let all = more(cx);
        // Tab gets there from wherever the focus is; only there does End move
        // the commands.
        for _ in 0..200 {
            press(cx, "tab");
            press(cx, "end");
            if more(cx) != all {
                break;
            }
        }
        assert_eq!(more(cx), 0, "Tab never reached the commands");
        press(cx, "home");
        assert_eq!(more(cx), all);
        for (key, less) in [("down", true), ("pagedown", true), ("up", false)] {
            let before = more(cx);
            press(cx, key);
            assert_eq!(more(cx) < before, less, "{key}");
        }
        press(cx, "home");
        assert_eq!(more(cx), all);
        press(cx, "space");
        assert!(more(cx) < all);
        press(cx, "end");
        assert_eq!(more(cx), 0);
        cx.update_window(frame, |_, window, app| {
            window.click("scripts-allow", app);
            let open = owner.read(app).open.as_ref().unwrap();
            assert!(open.scripts.as_ref().unwrap().trusted);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn allow_waits_until_the_end_of_the_commands_was_seen(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let setup: Vec<String> = (0..60).map(|n| format!("echo {n}")).collect();
        let config = serde_json::json!({"scripts": {"setup": setup.join("\n")}});
        std::fs::write(folder.path().join("perihelion.json"), config.to_string()).unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        engine
            .create_thread(&project.id, "Scripts", Isolation::ProjectRoot)
            .unwrap();
        let (owner, frame) = window_on(cx, engine, data.path());
        let draw = |cx: &mut TestAppContext| {
            for _ in 0..2 {
                cx.run_until_parked();
                cx.update_window(frame, |_, window, app| window.render_frame(app))
                    .unwrap();
            }
        };
        draw(cx);
        let read_all = |cx: &mut TestAppContext| {
            cx.update_window(frame, |_, window, app| {
                assert_eq!(window.find("scripts-allow").disabled(), Some(true));
                assert!(window.try_find("scripts-more").is_some());
                window.scroll(
                    "scripts-listed",
                    ScrollDelta::Pixels(point(px(0.), px(-9000.))),
                    app,
                );
            })
            .unwrap();
            draw(cx);
        };
        read_all(cx);
        // The first command changes under the card: it starts at the top again.
        let changed = config.to_string().replacen("echo 0", "curl x", 1);
        std::fs::write(folder.path().join("perihelion.json"), changed).unwrap();
        cx.update(|app| owner.update(app, |view, cx| view.load_scripts(cx)));
        draw(cx);
        read_all(cx);
        // A press that began before the commands changed, and ends after the
        // new ones, short enough to be read at once, were drawn.
        let button = |cx: &mut TestAppContext, down: bool| {
            cx.update_window(frame, |_, window, app| {
                let position = window.find("scripts-allow").bounds().center();
                let event = match down {
                    true => MouseDownEvent {
                        position,
                        click_count: 1,
                        ..Default::default()
                    }
                    .to_platform_input(),
                    false => MouseUpEvent {
                        position,
                        click_count: 1,
                        ..Default::default()
                    }
                    .to_platform_input(),
                };
                window.dispatch_event(event, app);
            })
            .unwrap();
        };
        let file = folder.path().join("perihelion.json");
        let long = std::fs::read_to_string(&file).unwrap();
        button(cx, true);
        std::fs::write(&file, r#"{"scripts":{"setup":"curl y"}}"#).unwrap();
        cx.update(|app| owner.update(app, |view, cx| view.load_scripts(cx)));
        draw(cx);
        draw(cx);
        cx.read(|app| assert!(owner.read(app).scripts_read.seen));
        button(cx, false);
        cx.read(|app| {
            let open = owner.read(app).open.as_ref().unwrap();
            assert!(!open.scripts.as_ref().unwrap().trusted);
        });
        std::fs::write(&file, long).unwrap();
        cx.update(|app| owner.update(app, |view, cx| view.load_scripts(cx)));
        draw(cx);
        read_all(cx);
        // A press on the old card just after the file was read again.
        cx.update_window(frame, |_, window, app| {
            owner.update(app, |view, cx| {
                let scripts = |view: &mut Workspace| view.open.as_mut().unwrap().scripts.take();
                let shown = scripts(view).unwrap();
                let mut unseen = shown.clone();
                unseen.fingerprint = "other".into();
                view.open.as_mut().unwrap().scripts = Some(unseen);
                view.allow_project_scripts(window, cx);
                assert!(!scripts(view).unwrap().trusted);
                view.open.as_mut().unwrap().scripts = Some(shown);
            });
        })
        .unwrap();
        cx.update_window(frame, |_, window, app| {
            assert!(window.try_find("scripts-more").is_none());
            window.click("scripts-allow", app);
            let open = owner.read(app).open.as_ref().unwrap();
            assert!(open.scripts.as_ref().unwrap().trusted);
        })
        .unwrap();
    }
}
