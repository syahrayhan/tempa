//! Project actions in a chat's terminals, asked for by name.

use gpui_kit::EntityId;
use perihelion_engine::ProjectAction;

use super::*;
use crate::terminal_view::TerminalExited;

#[derive(Default)]
pub(super) struct Actions {
    /// Those of the open chat's project, for the details card.
    pub(super) list: Vec<ProjectAction>,
    /// The terminals an action runs in, and its id.
    runs: HashMap<EntityId, String>,
}

impl Actions {
    pub(super) fn is_run(&self, tab: EntityId) -> bool {
        self.runs.contains_key(&tab)
    }
}

impl Workspace {
    pub(super) fn load_actions(&mut self) {
        self.actions.list = (self.open.as_ref())
            .and_then(|open| self.engine.project_actions(&open.project.id).ok())
            .unwrap_or_default();
    }

    /// Starts `action` in a terminal of `dir`, in the place of its finished one.
    fn start_action(
        &mut self,
        dir: PathBuf,
        action: &ProjectAction,
        env: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TerminalView>> {
        if self.held_by_cleanup(&dir, cx) {
            return None;
        }
        let (cwd, name, command) = (dir.clone(), action.name.clone(), &action.command);
        let view = cx.new(|cx| TerminalView::script(cwd, name, command, env, window, cx));
        cx.subscribe(&view, |_, _, _: &TerminalExited, cx| cx.notify())
            .detach();
        let finished = self.terminals.get(&dir).and_then(|tabs| {
            tabs.iter().position(|tab| {
                let run = self.actions.runs.get(&tab.entity_id());
                run == Some(&action.id) && !tab.read(cx).is_alive()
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
        self.actions
            .runs
            .insert(view.entity_id(), action.id.clone());
        cx.notify();
        Some(view)
    }

    /// Runs the action `id` of the open chat's project, as asked for.
    pub(super) fn run_action(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let actions = self.engine.project_actions(&open.project.id);
        let found = (actions.unwrap_or_default().into_iter()).find(|action| action.id == id);
        let Some(action) = found else {
            self.notice = Some("This project has no such action.".into());
            cx.notify();
            return;
        };
        let dir = self.terminal_dir();
        let env = self.shell_env_for(&dir);
        if let Some(view) = self.start_action(dir.clone(), &action, env, window, cx) {
            let tabs = self.terminals.get(&dir);
            let ix = tabs.and_then(|tabs| tabs.iter().position(|tab| *tab == view));
            if let Some(ix) = ix {
                self.active_terminal.insert(dir, ix);
                self.show_terminal(window, cx);
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, size};
    use perihelion_engine::Isolation;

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
}
