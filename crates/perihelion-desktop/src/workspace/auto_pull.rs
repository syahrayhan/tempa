//! "Automatically pull": fetches the projects that ask for it on the git fetch
//! interval and fast-forwards their default branch. A failure is quiet, and a
//! project whose fetches keep failing is tried less often.

use std::collections::{HashMap, HashSet};

use super::*;

/// How long after its `failures`th failed fetch in a row a project waits, as T3
/// Code: 30 seconds, doubled each time up to 15 minutes, never under `interval`.
fn retry_delay(failures: u32, interval: Duration) -> Duration {
    let backoff = 30 << failures.saturating_sub(1).min(5);
    Duration::from_secs(backoff.min(15 * 60)).max(interval)
}

impl Workspace {
    /// The first round runs at once; nothing is fetched while the fetch
    /// interval is off.
    pub(super) fn start_auto_pull(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut wait = 0;
            // Failed fetches in a row, and when the next one is due.
            let mut failed = HashMap::new();
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(wait))
                    .await;
                let Ok((background, host_power, engine)) = this.update(cx, |this, cx| {
                    (
                        this.background_work(cx),
                        this.host_power,
                        this.engine.clone(),
                    )
                }) else {
                    break;
                };
                let Some(background) = background.filter(|b| b.git_fetch_secs > 0) else {
                    // Looks again soon: the setting or the window may change.
                    wait = 60;
                    continue;
                };
                wait = background.git_fetch_secs.into();
                let now = cx.background_executor().now();
                let waiting: HashSet<PathBuf> = failed
                    .iter()
                    .filter(|(_, (_, due))| *due > now)
                    .map(|(root, _): (&PathBuf, _)| root.clone())
                    .collect();
                let looking = engine.clone();
                let fetched = cx
                    .background_spawn(async move {
                        let mut roots = looking.auto_pull_roots().unwrap_or_default();
                        roots.retain(|root| !waiting.contains(root));
                        // Asking the computer runs commands: only with work to do.
                        if roots.is_empty() || !background.allows(host_power()) {
                            return Vec::new();
                        }
                        roots
                            .into_iter()
                            .map(|root| {
                                let ok = looking.fetch_root(&root).is_ok();
                                (root, ok)
                            })
                            .collect()
                    })
                    .await;
                let mut roots = Vec::new();
                for (root, ok) in fetched {
                    if ok {
                        failed.remove(&root);
                        roots.push(root);
                    } else {
                        let failures = failed.get(&root).map_or(0, |(count, _)| *count) + 1;
                        let delay = retry_delay(failures, Duration::from_secs(wait));
                        failed.insert(root, (failures, now + delay));
                    }
                }
                for root in roots {
                    if Self::pull_root(&this, &engine, root, cx).await.is_err() {
                        return;
                    }
                }
            }
        })
        .detach();
    }

    /// Fast-forwards `root` unless a git step, a turn, a script or a terminal
    /// is at work in its checkout.
    // shortcut: a turn that starts after the claim, while git looks at the checkout and
    // merges, is not held back; git then refuses to overwrite its edits. A claim that a
    // starting turn waits for, when the app has one.
    pub(super) async fn pull_root(
        this: &WeakEntity<Self>,
        engine: &Engine,
        root: PathBuf,
        cx: &mut gpui_kit::AsyncApp,
    ) -> gpui_kit::Result<()> {
        let terminals: Vec<PathBuf> = this.update(cx, |this, cx| {
            this.terminals
                .iter()
                .filter(|(_, tabs)| tabs.iter().any(|tab| tab.read(cx).is_busy()))
                .map(|(folder, _)| folder.clone())
                .collect()
        })?;
        let (looking, dir) = (engine.clone(), root.clone());
        let checkout = cx
            .background_spawn(async move { looking.quiet_checkout(&dir, &terminals) })
            .await;
        let checkout = match checkout {
            Ok(Some(checkout)) => checkout,
            Ok(None) => return Ok(()),
            Err(error) => {
                log::debug!("automatic pull of {}: {error}", root.display());
                return Ok(());
            }
        };
        let claimed = this.update(cx, |this, cx| {
            let free = !checkout.chats.iter().any(|id| this.thread_busy(id))
                && this.git_busy.update(cx, |busy, cx| {
                    if checkout.folders.iter().any(|dir| busy.contains(dir)) {
                        return false;
                    }
                    busy.extend(checkout.folders.iter().cloned());
                    cx.notify();
                    true
                });
            free.then(|| this.git_busy.clone())
        })?;
        let Some(busy) = claimed else {
            return Ok(());
        };
        let (engine, dir) = (engine.clone(), root.clone());
        let pulled = cx
            .background_spawn(async move { engine.auto_pull(&dir) })
            .await;
        for folder in &checkout.folders {
            release_git(&busy, folder, cx);
        }
        match pulled {
            Ok(true) => this.update(cx, |this, cx| {
                let open = this.open.as_ref();
                if open.is_some_and(|open| checkout.folders.contains(&open.workdir)) {
                    this.refresh_side_data(cx);
                }
            })?,
            Ok(false) => {}
            Err(error) => log::debug!("automatic pull of {}: {error}", root.display()),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use gpui_kit::TestAppContext;

    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=P", "-c", "user.email=p@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[gpui_kit::test]
    fn the_first_round_pulls_a_project_that_asks_for_it(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (origin, clone) = (dir.path().join("origin"), dir.path().join("clone"));
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        git(&origin, &["commit", "-qm", "one", "--allow-empty"]);
        git(dir.path(), &["clone", "-q", "origin", "clone"]);
        git(&origin, &["commit", "-qm", "two", "--allow-empty"]);
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        engine.add_project(&clone).unwrap();
        engine
            .update_settings(|s| {
                s.auto_pull = true;
                s.set_power_profile(perihelion_engine::PowerProfile::Performance);
            })
            .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let data = dir.path().to_path_buf();
        cx.open_window(gpui_kit::size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data, window, cx));
            entity.update(app, |view, _| view.host_power = Default::default);
            gpui_kit::component::Root::new(entity, window, app)
        });
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(
            git(&clone, &["rev-parse", "HEAD"]),
            git(&origin, &["rev-parse", "HEAD"])
        );
    }

    #[gpui_kit::test]
    fn a_pull_waits_for_the_whole_checkout(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (origin, clone) = (dir.path().join("origin"), dir.path().join("clone"));
        std::fs::create_dir_all(origin.join("web")).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("web/a"), "a").unwrap();
        git(&origin, &["add", "."]);
        git(&origin, &["commit", "-qm", "one"]);
        git(dir.path(), &["clone", "-q", "origin", "clone"]);
        git(&origin, &["commit", "-qm", "two", "--allow-empty"]);
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let root = engine.add_project(&clone).unwrap().root_path;
        let web = engine.add_project(&clone.join("web")).unwrap();
        let chat = engine
            .create_thread(&web.id, "Busy", perihelion_engine::Isolation::ProjectRoot)
            .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let data = dir.path().to_path_buf();
        let (mut view, held) = (None, engine.clone());
        cx.open_window(gpui_kit::size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(held, data, window, cx));
            view = Some(entity.clone());
            gpui_kit::component::Root::new(entity, window, app)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        let root = PathBuf::from(root);
        engine.fetch_root(&root).unwrap();
        let pull = |cx: &mut TestAppContext| {
            let (this, engine, root) = (view.downgrade(), engine.clone(), root.clone());
            cx.spawn(move |mut cx| async move {
                Workspace::pull_root(&this, &engine, root, &mut cx)
                    .await
                    .unwrap();
            })
            .detach();
            cx.run_until_parked();
        };
        let head = || git(&clone, &["rev-parse", "HEAD"]);
        let before = head();

        // A turn of the folder below is being prepared.
        view.update(cx, |view, _| view.preparing.insert(chat.id.clone()));
        pull(cx);
        assert_eq!(head(), before);
        view.update(cx, |view, _| view.preparing.remove(&chat.id));
        // A git step holds the folder below.
        let web = PathBuf::from(&web.root_path);
        view.update(cx, |view, cx| {
            view.git_busy.update(cx, |busy, _| busy.insert(web.clone()))
        });
        pull(cx);
        assert_eq!(head(), before);
        view.update(cx, |view, cx| {
            view.git_busy.update(cx, |busy, _| busy.remove(&web))
        });

        pull(cx);
        assert_eq!(head(), git(&origin, &["rev-parse", "HEAD"]));
        assert!(view.read_with(cx, |view, cx| view.git_busy.read(cx).is_empty()));
    }

    #[test]
    fn failed_fetches_are_retried_later_each_time() {
        let secs = |failures, interval| {
            super::retry_delay(failures, Duration::from_secs(interval)).as_secs()
        };
        assert_eq!([secs(1, 15), secs(2, 15), secs(3, 15)], [30, 60, 120]);
        assert_eq!([secs(6, 15), secs(60, 15)], [900, 900]);
        assert_eq!(secs(1, 3600), 3600);
    }

    #[gpui_kit::test]
    fn a_project_whose_fetch_failed_waits_before_the_next(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let (origin, clone) = (dir.path().join("origin"), dir.path().join("clone"));
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        git(&origin, &["commit", "-qm", "one", "--allow-empty"]);
        git(dir.path(), &["clone", "-q", "origin", "clone"]);
        git(&origin, &["commit", "-qm", "two", "--allow-empty"]);
        let away = dir.path().join("away");
        std::fs::rename(&origin, &away).unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        engine.add_project(&clone).unwrap();
        engine
            .update_settings(|s| {
                s.auto_pull = true;
                s.set_power_profile(perihelion_engine::PowerProfile::Performance);
            })
            .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let data = dir.path().to_path_buf();
        cx.open_window(gpui_kit::size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data, window, cx));
            entity.update(app, |view, _| view.host_power = Default::default);
            gpui_kit::component::Root::new(entity, window, app)
        });
        let after = |cx: &mut TestAppContext, secs| {
            cx.executor().advance_clock(Duration::from_secs(secs));
            cx.run_until_parked();
        };
        after(cx, 1);
        std::fs::rename(&away, &origin).unwrap();
        let head = || git(&clone, &["rev-parse", "HEAD"]);
        let before = head();
        // The next round of the 15 second interval leaves it alone.
        after(cx, 15);
        assert_eq!(head(), before);
        after(cx, 16);
        assert_eq!(head(), git(&origin, &["rev-parse", "HEAD"]));
    }
}
