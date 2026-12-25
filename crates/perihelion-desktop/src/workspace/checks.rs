//! The project's check after a turn, and goal mode (`/goal`): the agent keeps
//! getting the check's failures back until it passes or the rounds run out.

use super::*;
use perihelion_engine::CheckOutcome;

/// Automatic fix rounds goal mode allows before it gives up.
pub(super) const GOAL_ROUNDS: u32 = 5;

/// Where a thread's check stands.
#[derive(Clone, Debug)]
pub(super) enum CheckView {
    Running,
    Done(CheckOutcome),
}

/// A goal the open thread works toward until its check passes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Goal {
    pub(super) text: String,
    /// Fix rounds sent so far.
    pub(super) round: u32,
    /// Set aside until `/goal resume`: no check runs for it.
    pub(super) paused: bool,
}

/// What goal mode does with a finished check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GoalStep {
    /// The check passed: the goal is reached.
    Reached,
    /// Send the failures back for fix round `n`.
    Retry(u32),
    /// Out of rounds: stop and leave it to the user.
    GiveUp,
}

/// The next step of a goal after a check, with the rounds used so far.
pub(super) fn goal_step(passed: bool, rounds_used: u32) -> GoalStep {
    if passed {
        GoalStep::Reached
    } else if rounds_used < GOAL_ROUNDS {
        GoalStep::Retry(rounds_used + 1)
    } else {
        GoalStep::GiveUp
    }
}

/// The first message of a goal.
pub(super) fn goal_prompt(goal: &str, check: &str) -> String {
    format!(
        "{}\n\nKeep working until the project's check (`{check}`) passes. I'll run it after \
         each of your turns and send you what fails.",
        goal.trim()
    )
}

impl Workspace {
    /// `/goal`: a new goal, or `clear`, `pause` and `resume`; alone it says
    /// what the goal is.
    pub(super) fn start_goal(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        let text = text.trim();
        // Whether the running turn is one the goal asked for.
        let working =
            open.running.is_some() && self.goals.get(&thread_id).is_some_and(|goal| !goal.paused);
        match text {
            "" => {
                self.notice = Some(match self.goals.get(&thread_id) {
                    Some(goal) if goal.paused => format!("Goal (paused): {}", goal.text).into(),
                    Some(goal) => format!("Goal: {}", goal.text).into(),
                    None => {
                        "Type the goal after /goal, for example /goal make the tests pass.".into()
                    }
                });
                cx.notify();
                return;
            }
            "clear" | "pause" => {}
            // Sent now, the goal's prompt would wait in the queue the stop
            // paused. The command stays for another Enter.
            _ if open
                .running
                .as_ref()
                .and_then(|key| self.live.get(key))
                .is_some_and(|live| live.stop_requested) =>
            {
                let command = format!("/goal {text}");
                self.composer
                    .update(cx, |state, cx| state.set_value(command, window, cx));
                self.notice =
                    Some("The turn is still stopping. Press Enter again in a moment.".into());
                cx.notify();
                return;
            }
            "resume" => {}
            _ => return self.set_goal(text.to_owned(), window, cx),
        }
        let Some(goal) = self.goals.get_mut(&thread_id) else {
            self.notice = Some("No goal is set.".into());
            cx.notify();
            return;
        };
        match text {
            "clear" => {
                self.goals.remove(&thread_id);
                self.notice = Some("Goal cleared.".into());
            }
            "pause" => {
                goal.paused = true;
                self.notice = Some("Goal paused. /goal resume continues it.".into());
            }
            _ if !goal.paused => {
                self.notice = Some("The goal is not paused.".into());
            }
            _ => {
                let text = goal.text.clone();
                return self.set_goal(text, window, cx);
            }
        }
        if working {
            self.queue.pause(thread_id);
            self.stop_turn(cx);
        }
        cx.notify();
    }

    fn set_goal(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        let scripts = open.scripts.as_ref();
        let Some(check) = scripts.and_then(|s| s.check.clone()) else {
            let file = scripts.map_or(perihelion_engine::PROJECT_CONFIG_FILE, |s| s.file);
            self.notice = Some(
                format!(
                    "Goal mode needs a \"check\" script in {file}, for example \"cargo test\"."
                )
                .into(),
            );
            // What was typed stays for another try.
            self.composer.update(cx, |state, cx| {
                state.set_value(format!("/goal {text}"), window, cx)
            });
            cx.notify();
            return;
        };
        let prompt = goal_prompt(&text, &check);
        self.goals.insert(
            thread_id.clone(),
            Goal {
                text,
                round: 0,
                paused: false,
            },
        );
        self.checks.remove(&thread_id);
        self.composer
            .update(cx, |state, cx| state.set_value(prompt, window, cx));
        self.send(window, cx);
        cx.notify();
    }

    /// Stops goal mode on `thread_id`.
    pub(super) fn stop_goal(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        if self.goals.remove(thread_id).is_some() {
            cx.notify();
        }
    }

    /// After a finished turn: runs the check when goal mode or the setting
    /// asks for it, then acts on the result.
    pub(super) fn after_turn(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        let goal = self.goals.get(thread_id).is_some_and(|goal| !goal.paused);
        if !goal && !self.settings.check_after_turn {
            return;
        }
        if matches!(self.checks.get(thread_id), Some(CheckView::Running)) {
            return;
        }
        self.checks.insert(thread_id.clone(), CheckView::Running);
        cx.notify();
        let engine = self.engine.clone();
        let id = thread_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let id = id.clone();
                    async move { engine.check_after_turn(&id, goal) }
                })
                .await;
            let _ = this.update(cx, |this, cx| this.check_finished(&id, result, cx));
        })
        .detach();
    }

    /// Re-runs the open thread's check by hand.
    pub(super) fn run_check_again(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        if matches!(self.checks.get(&thread_id), Some(CheckView::Running)) || open.running.is_some()
        {
            return;
        }
        let workdir = open.workdir.clone();
        if self.held_by_cleanup(&workdir, cx) {
            return;
        }
        self.checks.insert(thread_id.clone(), CheckView::Running);
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let id = thread_id.clone();
                    async move { engine.check_after_turn(&id, true) }
                })
                .await;
            let _ = this.update(cx, |this, cx| this.check_finished(&thread_id, result, cx));
        })
        .detach();
        cx.notify();
    }

    fn check_finished(
        &mut self,
        thread_id: &ThreadId,
        result: perihelion_engine::Result<Option<CheckOutcome>>,
        cx: &mut Context<Self>,
    ) {
        let outcome = match result {
            Ok(Some(outcome)) => outcome,
            Ok(None) => {
                self.checks.remove(thread_id);
                cx.notify();
                return;
            }
            Err(error) => {
                self.checks.remove(thread_id);
                self.fail("Couldn't run the check", error);
                cx.notify();
                return;
            }
        };
        self.checks
            .insert(thread_id.clone(), CheckView::Done(outcome.clone()));
        if let Some(goal) = self.goals.get_mut(thread_id).filter(|goal| !goal.paused) {
            match goal_step(outcome.passed, goal.round) {
                GoalStep::Reached => {
                    self.goals.remove(thread_id);
                    self.notify_thread(thread_id, NoticeKind::Completed, "reached its goal", cx);
                }
                GoalStep::Retry(round) => {
                    goal.round = round;
                    // Waits like the rest when the queue was paused during the check.
                    // A pause with nothing in it holds nothing back.
                    if !self.queue.has(thread_id) {
                        self.queue.resume(thread_id);
                    }
                    self.queue.push(thread_id.clone(), outcome.failure_prompt());
                    self.dispatch_queued_soon(cx);
                }
                GoalStep::GiveUp => {
                    self.goals.remove(thread_id);
                    self.notify_thread(
                        thread_id,
                        NoticeKind::Failed,
                        "stopped its goal: the check still fails",
                        cx,
                    );
                    self.notice = Some(
                        format!("Goal mode stopped after {GOAL_ROUNDS} fix rounds; the check still fails.")
                            .into(),
                    );
                }
            }
        } else if !outcome.passed {
            self.notify_thread(
                thread_id,
                NoticeKind::Failed,
                "finished, but its check fails",
                cx,
            );
        }
        cx.notify();
    }

    /// Sends the open thread's failed check to its agent.
    pub(super) fn send_check_failure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dictation_refuses_prompt(cx) {
            return;
        }
        let Some(open) = &self.open else { return };
        let Some(CheckView::Done(outcome)) = self.checks.get(&open.thread.id) else {
            return;
        };
        let prompt = outcome.failure_prompt();
        self.checks.remove(&open.thread.id.clone());
        self.composer
            .update(cx, |state, cx| state.set_value(prompt, window, cx));
        self.send(window, cx);
    }

    fn open_check_problem(
        &mut self,
        owner: &ThreadId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.open.as_ref().filter(|o| &o.thread.id == owner) else {
            return;
        };
        let Some(CheckView::Done(result)) = self.checks.get(owner) else {
            return;
        };
        if result.workdir != open.workdir {
            return;
        }
        let Some(problem) = result.problems.get(index).cloned() else {
            return;
        };
        self.open_surface(Surface::Files, window, cx);
        if let Some((explorer, _)) = &self.file_explorer {
            explorer.update(cx, |files, cx| files.open_problem(&problem, window, cx));
        }
    }

    /// The check and goal card above the composer.
    pub(super) fn render_check(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let thread_id = &open.thread.id;
        let goal = self.goals.get(thread_id);
        let check = self.checks.get(thread_id);
        if goal.is_none() && check.is_none() {
            let scripts = open.scripts.as_ref()?;
            if !scripts.trusted || scripts.check.is_none() || open.running.is_some() {
                return None;
            }
            return Some(
                h_flex()
                    .child(
                        Button::new("check-start")
                            .ghost()
                            .xsmall()
                            .label("Run check")
                            .tooltip("Run this worktree's configured check")
                            .on_click(cx.listener(|this, _, _, cx| this.run_check_again(cx))),
                    )
                    .into_any_element(),
            );
        }
        let palette = theme::palette(cx);
        let mono = cx.theme().mono_font_family.clone();
        let muted = cx.theme().muted_foreground;
        let mut card = v_flex()
            .px_3()
            .py_1p5()
            .gap_1()
            .rounded(cx.theme().radius)
            .bg(palette.inset)
            .text_xs();
        if let Some(goal) = goal {
            card = card.child(
                h_flex()
                    .gap_2()
                    .child(Icon::new(IconName::Play).xsmall())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(palette.text_secondary)
                            .child(format!("Goal: {}", goal.text)),
                    )
                    .child(div().text_color(muted).child(if goal.paused {
                        "paused".to_owned()
                    } else {
                        format!("fix round {} of {GOAL_ROUNDS}", goal.round)
                    }))
                    .child(
                        Button::new("goal-stop")
                            .ghost()
                            .xsmall()
                            .label("Stop goal")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(open) = &this.open {
                                    let id = open.thread.id.clone();
                                    this.stop_goal(&id, cx);
                                }
                            })),
                    ),
            );
        }
        match check {
            Some(CheckView::Running) => {
                card = card.child(div().text_color(muted).child("Running the check…"));
            }
            Some(CheckView::Done(outcome)) => {
                let seconds = outcome.duration.as_secs();
                let title = if outcome.passed {
                    format!("Check passed in {seconds}s")
                } else if outcome.timed_out {
                    "Check timed out".to_string()
                } else {
                    match outcome.exit_code {
                        Some(code) => format!("Check failed (exit {code}) after {seconds}s"),
                        None => "Check couldn't run".to_string(),
                    }
                };
                let failed = !outcome.passed;
                let idle = open.running.is_none();
                card = card
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Icon::new(if failed {
                                    IconName::CircleX
                                } else {
                                    IconName::CircleCheck
                                })
                                .xsmall(),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_medium()
                                    .text_color(palette.text_secondary)
                                    .child(format!("{title}  ·  {}", outcome.command)),
                            )
                            .when(failed && idle && goal.is_none(), |this| {
                                this.child(
                                    Button::new("check-send")
                                        .primary()
                                        .xsmall()
                                        .label("Send to agent")
                                        .tooltip("Send the failure to the agent to fix")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.send_check_failure(window, cx)
                                        })),
                                )
                            })
                            .when(idle, |this| {
                                this.child(
                                    Button::new("check-again")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::RefreshCw)
                                        .accessibility_label("Run the check again")
                                        .tooltip("Run the check again")
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.run_check_again(cx)),
                                        ),
                                )
                            })
                            .child(
                                Button::new("check-dismiss")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::X)
                                    .accessibility_label("Dismiss")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(open) = &this.open {
                                            let id = open.thread.id.clone();
                                            this.checks.remove(&id);
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(
                        !outcome.problems.is_empty() && outcome.workdir == open.workdir,
                        |this| {
                            this.child(
                                div()
                                    .font_medium()
                                    .child(format!("Problems ({})", outcome.problems.len())),
                            )
                            .child(
                                v_flex()
                                    .id("check-problems")
                                    .max_h(px(116.))
                                    .overflow_y_scroll()
                                    .children(outcome.problems.iter().enumerate().map(
                                        |(ix, problem)| {
                                            let thread = thread_id.clone();
                                            let path = format!(
                                                "{}:{}:{}",
                                                problem.path, problem.line, problem.column
                                            );
                                            let label = format!(
                                                "{} · {path} · {}",
                                                problem.severity.label(),
                                                problem.message
                                            );
                                            let hint = format!("{label} ({})", problem.code);
                                            Button::new(("check-problem", ix))
                                                .ghost()
                                                .xsmall()
                                                .w_full()
                                                .justify_start()
                                                .flex_none()
                                                .accessibility_label(hint.clone())
                                                .tooltip(hint)
                                                .child(div().min_w_0().truncate().child(label))
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.open_check_problem(
                                                            &thread, ix, window, cx,
                                                        )
                                                    },
                                                ))
                                        },
                                    )),
                            )
                        },
                    )
                    .when(failed, |this| {
                        this.child(
                            div()
                                .font_family(mono)
                                .text_color(muted)
                                .child(outcome.tail(6)),
                        )
                    });
            }
            None => {}
        }
        Some(card.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fixture's actual analyzer can replace the CI shell stand-in on a machine
    /// with the Dart SDK. Both variants enter through the same on-screen controls.
    #[gpui_kit::test]
    fn check_problem_opens_the_worktree_file_and_review_shows_the_rerun_fix(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{base::Root, test::TestWindowExt as _};
        const SOURCE: &str = include_str!("../../../../examples/flutter-check/lib/main.dart");
        let data = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("lib")).unwrap();
        let main_file = root.path().join("lib/main.dart");
        std::fs::write(&main_file, SOURCE).unwrap();
        std::fs::write(
            root.path().join("pubspec.yaml"),
            include_str!("../../../../examples/flutter-check/pubspec.yaml"),
        )
        .unwrap();
        let config = if std::env::var_os("PERIHELION_TEST_REAL_DART").is_some() {
            include_str!("../../../../examples/flutter-check/perihelion.json").into()
        } else {
            let script = "if grep -Fq 'print(missingName)' lib/main.dart; then echo 'ERROR|COMPILE_TIME_ERROR|UNDEFINED_IDENTIFIER|lib/main.dart|2|9|11|Undefined name.'; exit 3; fi";
            serde_json::json!({"scripts":{"check":script}}).to_string()
        };
        std::fs::write(root.path().join("perihelion.json"), config).unwrap();
        std::fs::write(
            root.path().join(".gitignore"),
            ".dart_tool/\npubspec.lock\n",
        )
        .unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .current_dir(root.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "--quiet", "--template=", "-b", "main"]);
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Perihelion Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "Seed check fixture",
        ]);
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(root.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Check fixture", Isolation::Worktree)
            .unwrap();
        let workdir = engine.workdir_of(&thread.id).unwrap();
        assert_ne!(workdir, root.path().canonicalize().unwrap());
        let file = workdir.join("lib/main.dart");
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(1350.), px(900.)), |w, cx| {
            let ws = cx.new(|cx| Workspace::new(engine, data.path().into(), w, cx));
            ws.update(cx, |ws, _| ws.settings.desktop_notifications = false);
            view = Some(ws.clone());
            Root::new(ws, w, cx)
        });
        let view = view.unwrap();
        macro_rules! frame {
            ($w:ident,$app:ident,$body:expr) => {{
                cx.run_until_parked();
                cx.update_window(handle.into(), |_, $w, $app| {
                    $w.render_frame($app);
                    $body
                })
                .unwrap()
            }};
        }
        frame!(w, app, {
            assert!(
                w.try_find("check-start").is_none(),
                "must ask for script trust first"
            );
            w.click("scripts-allow", app);
        });
        frame!(w, app, w.click("check-start", app));
        frame!(w, app, {
            let state = view.read(app);
            let Some(CheckView::Done(failed)) = state.checks.get(&thread.id) else {
                panic!("the first check must report the analyzer failure");
            };
            assert!(!failed.passed);
            assert_eq!(failed.workdir, workdir);
            let [problem] = failed.problems.as_slice() else {
                panic!("expected one diagnostic: {:?}", failed.problems);
            };
            assert_eq!(problem.path, "lib/main.dart");
            assert_eq!((problem.line, problem.column), (2, 9));
            w.click(("check-problem", 0usize), app);
        });
        frame!(w, app, {
            assert!(w.try_find("file-edit-save").is_some());
            w.input("'hello'); //", app);
        });
        frame!(w, app, w.click("file-edit-save", app));
        frame!(w, app, {
            assert_eq!(
                std::fs::read_to_string(&file).unwrap(),
                SOURCE.replace("print(missingName)", "print('hello'); //missingName)")
            );
            w.click("check-again", app);
        });
        frame!(w, app, {
            assert!(w.try_find(("check-problem", 0usize)).is_none());
            assert!(
                matches!(view.read(app).checks.get(&thread.id), Some(CheckView::Done(outcome)) if outcome.passed)
            );
            view.update(app, |ws, cx| ws.open_command_palette(w, cx));
        });
        frame!(w, app, w.input("Open diff review", app));
        frame!(w, app, {
            assert_eq!(
                w.find(("palette-row", 0usize)).label(),
                Some("Open diff review")
            );
            w.click(("palette-row", 0usize), app);
        });
        frame!(w, app, {
            assert!(
                w.try_find("review-scope").is_some(),
                "the diff must be open"
            );
        });
        frame!(w, app, {
            assert!(
                w.try_find("review-header:lib/main.dart").is_some(),
                "the selected diff must load"
            );
            let diff = view.read(app).engine.diff(&thread.id).unwrap();
            assert!(diff.contains("-  print(missingName);"), "{diff}");
            assert!(
                diff.contains("+  print('hello'); //missingName);"),
                "{diff}"
            );
            assert_eq!(diff.matches("diff --git ").count(), 1, "{diff}");
        });
        assert_eq!(std::fs::read_to_string(main_file).unwrap(), SOURCE);
    }

    #[gpui_kit::test]
    fn a_goal_that_cannot_start_stays_in_the_composer(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, ids, _dirs) =
            crate::workspace::shortcuts::tests::window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.composer
                    .update(cx, |input, cx| input.set_value("/goal fix it", w, cx));
                view.submit(w, cx);
                assert!(view.notice.as_ref().unwrap().contains("check"));
                assert_eq!(view.composer.read(cx).value().as_ref(), "/goal fix it");
            });
        })
        .unwrap();
    }

    #[test]
    fn goal_steps_until_the_rounds_run_out() {
        assert_eq!(goal_step(true, 0), GoalStep::Reached);
        assert_eq!(goal_step(true, GOAL_ROUNDS), GoalStep::Reached);
        assert_eq!(goal_step(false, 0), GoalStep::Retry(1));
        assert_eq!(
            goal_step(false, GOAL_ROUNDS - 1),
            GoalStep::Retry(GOAL_ROUNDS)
        );
        assert_eq!(goal_step(false, GOAL_ROUNDS), GoalStep::GiveUp);
    }

    #[test]
    fn goal_prompt_names_the_check() {
        let prompt = goal_prompt(" make login work ", "npm test");
        assert!(prompt.starts_with("make login work\n\n"));
        assert!(prompt.contains("`npm test`"));
    }

    #[gpui_kit::test]
    fn goal_is_shown_paused_resumed_and_cleared(cx: &mut gpui_kit::TestAppContext) {
        let (view, window, ids, _dirs) =
            super::super::shortcuts::tests::window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            view.update(app, |ws, cx| {
                ws.open_thread(&ids[0], w, cx);
                let goal = |ws: &Workspace| ws.goals.get(&ids[0]).map(|goal| goal.paused);
                ws.start_goal("pause", w, cx);
                assert_eq!(ws.notice.as_deref(), Some("No goal is set."));
                ws.goals.insert(
                    ids[0].clone(),
                    Goal {
                        text: "ship it".into(),
                        round: 0,
                        paused: false,
                    },
                );
                ws.start_goal("", w, cx);
                assert_eq!(ws.notice.as_deref(), Some("Goal: ship it"));
                ws.start_goal(" pause ", w, cx);
                assert_eq!(goal(ws), Some(true));
                ws.start_goal("", w, cx);
                assert_eq!(ws.notice.as_deref(), Some("Goal (paused): ship it"));
                ws.start_goal("clear", w, cx);
                assert_eq!(goal(ws), None);
            });
        })
        .unwrap();
    }
}
