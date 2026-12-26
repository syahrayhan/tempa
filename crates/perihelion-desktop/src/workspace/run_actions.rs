//! Project actions in a chat's terminals: asked for by name, on a new
//! worktree, and when a chat settles.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_channel::{Receiver, TryRecvError};
use gpui_kit::{AsyncWindowContext, EntityId};
use perihelion_engine::{ProjectAction, normalize_address, stop_process};

use super::workspace_choice::{draft_of, task_of};
use super::*;
use crate::terminal_view::TerminalExited;

// shortcut: every chat is looked at on each tick, as the sidebar does on each
// redraw; note settling where it happens if thousands of chats make it show.
const TICK: Duration = Duration::from_secs(3);
/// A settle action still running after this no longer holds up the next one, as
/// in T3 Code.
const SETTLE_HOLD: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(super) struct Actions {
    /// Those of the open chat's project, for the details card.
    pub(super) list: Vec<ProjectAction>,
    /// The terminals an action runs in.
    runs: HashMap<EntityId, Run>,
    /// Settled chats whose action waits for the one before it.
    queue: VecDeque<ThreadId>,
    /// The settle action that runs now, and since when.
    settling: Option<(EntityId, std::time::Instant)>,
    /// The new worktrees whose first message waits for their action.
    pub(super) waiting: HashMap<ThreadId, Wait>,
}

/// A message that has not left yet.
pub(super) struct Wait {
    /// Set by Stop: nothing is sent.
    pub(super) stop: Arc<AtomicBool>,
    /// The chat whose saved draft is that message, sent to several models.
    source: Option<ThreadId>,
}

struct Run {
    action: String,
    thread: ThreadId,
    settle: bool,
    stop_on_settle: bool,
    /// Whether the chat was settled when last looked at: only settling stops.
    was_settled: bool,
}

impl Actions {
    pub(super) fn is_run(&self, tab: EntityId) -> bool {
        self.runs.contains_key(&tab)
    }

    /// A settle action must not count as work, or a chat that settled by being
    /// quiet would come back, settle again and run it again.
    pub(super) fn is_settle_run(&self, tab: EntityId) -> bool {
        self.runs.get(&tab).is_some_and(|run| run.settle)
    }
}

impl Workspace {
    pub(super) fn load_actions(&mut self) {
        self.actions.list = (self.open.as_ref())
            .and_then(|open| self.engine.project_actions(&open.project.id).ok())
            .unwrap_or_default();
    }

    /// Starts `action` in a terminal of `dir`, in the place of its finished one.
    #[allow(clippy::too_many_arguments)]
    fn start_action(
        &mut self,
        dir: PathBuf,
        thread: &ThreadId,
        action: &ProjectAction,
        env: Vec<(String, String)>,
        settle: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TerminalView>> {
        if self.held_by_cleanup(&dir, cx) {
            return None;
        }
        let (cwd, name, command) = (dir.clone(), action.name.clone(), &action.command);
        let view = cx.new(|cx| TerminalView::script(cwd, name, command, env, window, cx));
        cx.subscribe_in(
            &view,
            window,
            |this, view, ended: &TerminalExited, window, cx| {
                // A settle action that worked leaves nothing behind.
                if this.actions.is_settle_run(view.entity_id()) && ended.0 == Some(0) {
                    this.close_action_tab(view.entity_id(), window, cx);
                }
                cx.notify();
            },
        )
        .detach();
        let finished = self.terminals.get(&dir).and_then(|tabs| {
            tabs.iter().position(|tab| {
                let run = self.actions.runs.get(&tab.entity_id());
                run.is_some_and(|run| run.action == action.id) && !tab.read(cx).is_alive()
            })
        });
        let tabs = self.terminals.entry(dir.clone()).or_default();
        match finished {
            Some(ix) => {
                let old = std::mem::replace(&mut tabs[ix], view.clone());
                self.actions.runs.remove(&old.entity_id());
                if let Some(groups) = self.terminal_groups.get_mut(&dir) {
                    groups.replace(old.entity_id(), view.entity_id());
                }
            }
            None => tabs.push(view.clone()),
        }
        let was_settled = (self.projects.iter().flat_map(|entry| &entry.threads))
            .find(|found| found.id == *thread)
            .is_some_and(|found| self.thread_flags(found).settled);
        self.actions.runs.insert(
            view.entity_id(),
            Run {
                action: action.id.clone(),
                thread: thread.clone(),
                settle,
                stop_on_settle: action.stop_on_settle,
                was_settled,
            },
        );
        cx.notify();
        Some(view)
    }

    /// Puts `view`'s tab on screen with the terminal, and the action's preview
    /// beside it. An action that started by itself takes no keys (`focus`).
    #[allow(clippy::too_many_arguments)]
    fn show_action(
        &mut self,
        dir: PathBuf,
        view: &Entity<TerminalView>,
        action: &ProjectAction,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ix =
            (self.terminals.get(&dir)).and_then(|tabs| tabs.iter().position(|tab| tab == view));
        let Some(ix) = ix else { return };
        self.active_terminal.insert(dir, ix);
        if focus {
            self.show_terminal(window, cx);
        } else {
            self.reveal_terminal(window, cx);
            cx.notify();
        }
        // The preview is the app's own browser, which only macOS has.
        if cfg!(target_os = "macos")
            && action.auto_open_preview
            && let Some(url) = &action.preview_url
        {
            let url = normalize_address(url);
            if url.starts_with("http://") || url.starts_with("https://") {
                self.open_in_app_browser(&url, window, cx);
            }
        }
    }

    /// Runs the action `id` of the open chat's project, as asked for.
    pub(super) fn run_action(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let (thread, project) = (open.thread.id.clone(), open.project.id.clone());
        let actions = self.engine.project_actions(&project).unwrap_or_default();
        let Some(action) = actions.into_iter().find(|action| action.id == id) else {
            self.notice = Some("This project has no such action.".into());
            cx.notify();
            return;
        };
        let dir = self.terminal_dir();
        let env = self.shell_env_for(&dir);
        if let Some(view) = self.start_action(dir.clone(), &thread, &action, env, false, window, cx)
        {
            self.show_action(dir, &view, &action, true, window, cx);
        }
    }

    /// Runs `action` on the new worktree of `thread`. When the agent is to wait
    /// for it, returns what closes once it ended or its terminal was closed.
    fn start_worktree_action(
        &mut self,
        thread: &ThreadId,
        action: &ProjectAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Receiver<()>> {
        let found = self.engine.store().get_thread(thread).ok().flatten()?;
        let dir = self.engine.workdir(&found).ok()?;
        let env = self.engine.worktree_env(&found).unwrap_or_default();
        let view = self.start_action(dir.clone(), thread, action, env, false, window, cx)?;
        let shown = (self.open.as_ref()).is_some_and(|open| open.thread.id == *thread);
        if shown && self.terminal_dir() == dir {
            self.show_action(dir, &view, action, false, window, cx);
        }
        if action.run_async || !view.read(cx).is_alive() {
            return None;
        }
        let (done, wait) = async_channel::bounded::<()>(1);
        cx.subscribe(&view, move |_, _, _: &TerminalExited, _| {
            let _ = done.try_send(());
        })
        .detach();
        self.progress(format!(
            "Waiting for “{}” to finish. Close its terminal to start now.",
            action.name
        ));
        cx.notify();
        Some(wait)
    }

    /// Holds the message of `thread` until `action` ended, when it says so.
    /// Returns the flag that Stop sets.
    pub(super) fn hold_for_action(
        &mut self,
        thread: &ThreadId,
        action: &ProjectAction,
        stop: Arc<AtomicBool>,
    ) {
        if !action.run_async {
            let wait = Wait { stop, source: None };
            self.actions.waiting.insert(thread.clone(), wait);
        }
    }

    /// Keeps the saved draft of `source`, a message to several models, while
    /// one of its `chats` still waits to get it.
    pub(super) fn hold_draft_for_waits(&mut self, source: &ThreadId, chats: &[ThreadId]) {
        for chat in chats {
            if let Some(wait) = self.actions.waiting.get_mut(chat) {
                wait.source = Some(source.clone());
            }
        }
        let mut waits = self.actions.waiting.values();
        if waits.any(|wait| wait.source.as_ref() == Some(source)) {
            self.sending_draft.insert(source.clone());
        }
    }

    /// The turn of `thread` began, or will not.
    pub(super) fn end_wait(&mut self, thread: &ThreadId, cx: &mut Context<Self>) {
        let wait = self.actions.waiting.remove(thread);
        let Some(source) = wait.and_then(|wait| wait.source) else {
            return;
        };
        let mut waits = self.actions.waiting.values();
        if !waits.any(|wait| wait.source.as_ref() == Some(&source)) {
            self.release_sending_draft(&source, cx);
        }
    }

    /// [`Self::start_worktree_action`], then the wait it asks for, which Stop
    /// ends too.
    pub(super) async fn run_worktree_action(
        this: &WeakEntity<Self>,
        thread: ThreadId,
        action: ProjectAction,
        stop: &AtomicBool,
        cx: &mut AsyncWindowContext,
    ) {
        let started = this.update_in(cx, |this, window, cx| {
            this.start_worktree_action(&thread, &action, window, cx)
        });
        let Ok(Some(wait)) = started else { return };
        while matches!(wait.try_recv(), Err(TryRecvError::Empty)) && !stop.load(Ordering::Relaxed) {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
        }
    }

    /// The first turn of a new worktree: its action, the wait for it, then
    /// the message.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn launch_after_action(
        &mut self,
        action: ProjectAction,
        target: TurnTarget,
        choice: AgentChoice,
        message: TurnMessage,
        images: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let thread = target.thread_id.clone();
        // Nothing else is sent to the chat meanwhile.
        self.preparing.insert(thread.clone());
        let stop = Arc::new(AtomicBool::new(false));
        self.hold_for_action(&thread, &action, stop.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            Self::run_worktree_action(&this, thread.clone(), action, &stop, cx).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.preparing.remove(&thread);
                let (unsent, task) = (draft_of(&message), task_of(&message));
                let started = if stop.load(Ordering::Relaxed) {
                    this.notice = Some("Stopped. Nothing was sent.".into());
                    false
                } else {
                    this.launch_turn(target, choice, message, images, window, cx)
                };
                if !started {
                    if let Some(dispatch) = &task {
                        let why = this.notice.clone();
                        let why = why.as_deref().unwrap_or("Couldn't start the turn.");
                        this.task_run_failed(dispatch, why, cx);
                    }
                    this.not_sent(&thread, unsent, task, window, cx);
                }
                this.end_wait(&thread, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Looks for chats that settled and for changed project icons, for as long
    /// as the window is open. Neither waits for the other: a repository's
    /// picture can take seconds to draw.
    pub(super) fn start_settle_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(engine) = this.update(cx, |this, _| this.engine.clone()) else {
                    break;
                };
                if cx
                    .background_spawn(async move { engine.refresh_file_icons() })
                    .await
                {
                    let _ = this.update(cx, |this, cx| {
                        this.reload_projects();
                        cx.notify();
                    });
                }
                cx.background_executor().timer(TICK).await;
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let open = this.update_in(cx, |this, window, cx| this.settle_tick(window, cx));
                if open.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn settle_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chats: Vec<(ThreadId, bool)> = (self.projects.iter())
            .flat_map(|entry| &entry.threads)
            .map(|thread| (thread.id.clone(), self.thread_flags(thread).settled))
            .collect();
        // Nothing read yet would make every old settled chat look new later.
        if chats.is_empty() {
            return;
        }
        self.stop_settled(&chats, window, cx);
        match self.engine.newly_settled(&chats) {
            Ok(new) => self.actions.queue.extend(new),
            Err(error) => log::warn!("noting settled chats: {error}"),
        }
        self.next_settle_action(window, cx);
    }

    /// Ends the actions marked "Stop when the thread settles" of chats that
    /// just did, and all they started.
    fn stop_settled(
        &mut self,
        chats: &[(ThreadId, bool)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut stopped = Vec::new();
        for (tab, run) in &mut self.actions.runs {
            let settled = chats.iter().any(|(id, on)| *on && *id == run.thread);
            let was = std::mem::replace(&mut run.was_settled, settled);
            if run.stop_on_settle && settled && !was {
                stopped.push(*tab);
            }
        }
        for tab in stopped {
            let view = (self.terminals.values().flatten()).find(|view| view.entity_id() == tab);
            let pid = view.and_then(|view| view.read(cx).process_id());
            cx.spawn_in(window, async move |this, cx| {
                // The whole tree goes first: closing the tab ends the shell only.
                if let Some(pid) = pid {
                    cx.background_executor()
                        .spawn(async move {
                            if let Some(started) = perihelion_acp::processes::started_at(pid)
                                && let Err(error) = stop_process(pid, &started)
                            {
                                log::warn!("stopping a settled chat's action: {error}");
                            }
                        })
                        .await;
                }
                let _ = this.update_in(cx, |this, window, cx| {
                    this.close_action_tab(tab, window, cx)
                });
            })
            .detach();
        }
    }

    /// Starts the next settled chat's action once the one before has ended.
    fn next_settle_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((tab, since)) = self.actions.settling {
            let view = (self.terminals.values().flatten()).find(|view| view.entity_id() == tab);
            if view.is_some_and(|view| view.read(cx).is_alive()) && since.elapsed() < SETTLE_HOLD {
                return;
            }
            self.actions.settling = None;
        }
        while let Some(id) = self.actions.queue.pop_front() {
            if let Some(tab) = self.start_settle_action(&id, window, cx) {
                self.actions.settling = Some((tab, std::time::Instant::now()));
                return;
            }
        }
    }

    fn start_settle_action(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<EntityId> {
        let threads = || self.projects.iter().flat_map(|entry| &entry.threads);
        let thread = threads().find(|thread| thread.id == *id)?;
        // Woken again, or another chat still works in the same folder.
        let in_use = threads().any(|other| {
            other.worktree_path == thread.worktree_path && !self.thread_flags(other).settled
        });
        if !self.thread_flags(thread).settled || in_use {
            return None;
        }
        let action = self.engine.settle_action(thread).ok().flatten()?;
        let dir = self.engine.workdir(thread).ok()?;
        let env = self.engine.worktree_env(thread).unwrap_or_default();
        let view = self.start_action(dir, id, &action, env, true, window, cx)?;
        Some(view.entity_id())
    }

    /// Closes the terminal tab `tab`, in whatever folder it is.
    pub(super) fn close_action_tab(
        &mut self,
        tab: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = self.terminals.iter().find_map(|(dir, tabs)| {
            let ix = tabs.iter().position(|view| view.entity_id() == tab)?;
            Some((dir.clone(), ix))
        });
        if let Some((dir, ix)) = found {
            self.actions.runs.remove(&tab);
            // Closed by itself: the keys stay where they are.
            let closing = self.terminals[&dir][ix].read(cx).focus_handle();
            let focused = window.focused(cx).filter(|focus| *focus != closing);
            self.close_terminal_in(dir, ix, window, cx);
            if let Some(focused) = focused {
                window.focus(&focused, cx);
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, size};
    use perihelion_engine::{CustomProviderConfig, Isolation};

    type Owned = (Entity<Workspace>, gpui_kit::AnyWindowHandle);

    fn action(id: &str, command: &str) -> ProjectAction {
        ProjectAction {
            id: id.into(),
            name: id.into(),
            command: command.into(),
            ..Default::default()
        }
    }

    /// A repository with one commit, a chat of it in a new worktree, and a
    /// window on them.
    fn window(
        cx: &mut TestAppContext,
        actions: Vec<ProjectAction>,
    ) -> (Owned, Thread, PathBuf, [tempfile::TempDir; 2]) {
        let [data, folder] = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        perihelion_git::init_repository(folder.path()).unwrap();
        let committed = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false", "commit", "-q"])
            .args(["--allow-empty", "-m", "first"])
            .current_dir(folder.path())
            .status()
            .unwrap();
        assert!(committed.success());
        // Real shells answer from their own threads.
        cx.executor().allow_parking();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine
            .update_settings(|s| s.project_actions = actions)
            .unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Work", Isolation::Worktree)
            .unwrap();
        let workdir = engine.workdir(&thread).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        cx.run_until_parked();
        let owner = (owner.unwrap(), frame.into());
        let id = thread.id.clone();
        update(cx, &owner, |ws, window, cx| ws.open_thread(&id, window, cx));
        (owner, thread, workdir, [data, folder])
    }

    fn update<T>(
        cx: &mut TestAppContext,
        (owner, frame): &Owned,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> T,
    ) -> T {
        let done = cx
            .update_window(*frame, |_, window, app| {
                owner.update(app, |ws, cx| act(ws, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        done
    }

    /// Lets the shells run until `done`.
    fn until(cx: &mut TestAppContext, owner: &Owned, done: impl Fn(&Workspace, &App) -> bool) {
        for _ in 0..1000 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            if cx.read(|app| done(owner.0.read(app), app)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the shell never got there");
    }

    fn action_tabs(ws: &Workspace) -> usize {
        (ws.terminals.values().flatten())
            .filter(|tab| ws.actions.is_run(tab.entity_id()))
            .count()
    }

    fn idle(ws: &Workspace, app: &App) -> bool {
        (ws.terminals.values().flatten())
            .filter(|tab| ws.actions.is_run(tab.entity_id()))
            .all(|tab| !tab.read(app).is_alive())
    }

    #[gpui_kit::test]
    fn an_action_runs_in_the_chats_folder_and_again_in_its_finished_tab(cx: &mut TestAppContext) {
        let (owner, _, workdir, _dirs) = window(cx, vec![action("Run", "echo x >> ran")]);
        let lines = |count: usize| {
            let file = workdir.join("ran");
            move |_: &Workspace, _: &App| {
                std::fs::read_to_string(&file).is_ok_and(|text| text.lines().count() == count)
            }
        };
        for count in [1, 2] {
            update(cx, &owner, |ws, window, cx| {
                ws.run_action("Run", window, cx)
            });
            until(cx, &owner, lines(count));
            until(cx, &owner, idle);
        }
        update(cx, &owner, |ws, _, cx| {
            assert_eq!(action_tabs(ws), 1);
            // Named "Run", it is still not the file's run script.
            assert!(ws.run_tab(cx).is_none());
            assert_eq!(ws.actions.list.len(), 1);
        });
    }

    #[gpui_kit::test]
    fn settling_runs_its_action_once_and_stops_what_it_should(cx: &mut TestAppContext) {
        let server = ProjectAction {
            stop_on_settle: true,
            ..action("server", "echo $$ > server.pid; sleep 60")
        };
        let settle = ProjectAction {
            run_on_settle: true,
            ..action("tidy", "echo x >> tidied")
        };
        let (owner, thread, workdir, _dirs) = window(cx, vec![server, settle.clone()]);
        update(cx, &owner, |ws, window, cx| {
            ws.settle_tick(window, cx);
            ws.run_action("server", window, cx);
        });
        let pid = workdir.join("server.pid");
        until(cx, &owner, |_, _| {
            std::fs::read_to_string(&pid).is_ok_and(|text| text.ends_with('\n'))
        });
        let settled = |cx: &mut TestAppContext, on: bool| {
            let id = thread.id.clone();
            update(cx, &owner, move |ws, window, cx| {
                ws.settings = ws.engine.settle_threads(&[id.as_str()], on).unwrap();
                ws.settle_tick(window, cx);
            });
        };
        settled(cx, true);
        // The server is ended, the action runs and its tab goes with it.
        until(cx, &owner, |ws, _| action_tabs(ws) == 0);
        let tidied = workdir.join("tidied");
        assert_eq!(std::fs::read_to_string(&tidied).unwrap(), "x\n");
        update(cx, &owner, |ws, window, cx| ws.settle_tick(window, cx));
        assert_eq!(cx.read(|app| action_tabs(owner.0.read(app))), 0);
        // One that fails keeps its terminal.
        settled(cx, false);
        update(cx, &owner, |ws, _, _| {
            let failing = ProjectAction {
                command: "exit 3".into(),
                ..settle
            };
            ws.engine
                .update_settings(|s| s.project_actions = vec![failing])
                .unwrap();
        });
        settled(cx, true);
        until(cx, &owner, |ws, app| action_tabs(ws) == 1 && idle(ws, app));
    }

    #[gpui_kit::test]
    fn the_first_message_of_a_new_worktree_waits_for_an_action_that_says_so(
        cx: &mut TestAppContext,
    ) {
        let setup = ProjectAction {
            run_on_worktree_create: true,
            run_async: false,
            ..action("up", "while [ ! -e go ]; do sleep 0.05; done")
        };
        let (owner, thread, workdir, _dirs) = window(cx, vec![setup]);
        let id = thread.id.clone();
        let cwd = workdir.clone();
        update(cx, &owner, move |ws, window, cx| {
            let agent = ws
                .engine
                .add_custom_provider(CustomProviderConfig {
                    id: String::new(),
                    label: "Mine".into(),
                    program: "/usr/bin/true".into(),
                    args: Vec::new(),
                    env: Vec::new(),
                    default_model: "m".into(),
                    enabled: true,
                    registry: None,
                })
                .unwrap();
            ws.reload_agents();
            let (choice, _) = ws
                .agent_for(&thread.project_id, Some((agent, String::new())))
                .unwrap();
            let target = TurnTarget {
                thread_id: thread.id.clone(),
                workdir: cwd,
                model: Some("m".into()),
                options: Default::default(),
            };
            let sent = ws.launch_turn(
                target,
                choice,
                TurnMessage::Typed("hello".into()),
                Vec::new(),
                window,
                cx,
            );
            assert!(sent);
        });
        let said = |ws: &Workspace| !ws.engine.store().list_items(&id).unwrap().is_empty();
        until(cx, &owner, |ws, _| action_tabs(ws) == 1);
        for _ in 0..5 {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
        cx.read(|app| {
            let ws = owner.0.read(app);
            assert!(ws.preparing.contains(&id) && !said(ws));
        });
        // Closing its terminal ends the wait too.
        update(cx, &owner, |ws, window, cx| {
            let tab = (ws.terminals.values().flatten())
                .map(|tab| tab.entity_id())
                .find(|tab| ws.actions.is_run(*tab))
                .unwrap();
            ws.close_action_tab(tab, window, cx);
        });
        until(cx, &owner, |ws, _| said(ws));
    }

    // The app's own browser is macOS only.
    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn an_action_opens_its_preview_only_when_it_says_so(cx: &mut TestAppContext) {
        let web = |id: &str, url: &str, open| ProjectAction {
            preview_url: Some(url.into()),
            auto_open_preview: open,
            ..action(id, "true")
        };
        let actions = vec![
            web("quiet", "localhost:4000", false),
            web("file", "file:///etc/hosts", true),
            web("web", "localhost:5173", true),
        ];
        let (owner, _, workdir, _dirs) = window(cx, actions);
        let shown = |cx: &mut TestAppContext, id: &'static str| {
            let dir = workdir.clone();
            update(cx, &owner, move |ws, window, cx| {
                ws.run_action(id, window, cx);
                ws.browser_urls.get(&dir).cloned()
            })
        };
        assert_eq!(shown(cx, "quiet"), None);
        assert_eq!(shown(cx, "file"), None);
        assert_eq!(shown(cx, "web").as_deref(), Some("http://localhost:5173"));
    }
}
