//! "Automatically pull": fetches the projects that ask for it on the git fetch
//! interval and fast-forwards their default branch. A failure is quiet and the
//! next fetch tries again.

use std::path::Path;

use super::*;

impl Workspace {
    /// The first round runs at once; nothing is fetched while the fetch
    /// interval is off.
    pub(super) fn start_auto_pull(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut wait = 0;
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
                let looking = engine.clone();
                let roots = cx
                    .background_spawn(async move {
                        let roots = looking.auto_pull_roots().unwrap_or_default();
                        // Asking the computer runs commands: only with work to do.
                        if roots.is_empty() || !background.allows(host_power()) {
                            return Vec::new();
                        }
                        // Offline or without a remote: the next round tries again.
                        roots
                            .into_iter()
                            .filter(|root| looking.fetch_root(root).is_ok())
                            .collect()
                    })
                    .await;
                for root in roots {
                    if Self::pull_root(&this, &engine, root, cx).await.is_err() {
                        return;
                    }
                }
            }
        })
        .detach();
    }

    /// Fast-forwards `root` unless a git step or a turn is at work there.
    pub(super) async fn pull_root(
        this: &WeakEntity<Self>,
        engine: &Engine,
        root: PathBuf,
        cx: &mut gpui_kit::AsyncApp,
    ) -> gpui_kit::Result<()> {
        let claimed = this.update(cx, |this, cx| {
            let at_work = this
                .projects
                .iter()
                .flat_map(|entry| &entry.threads)
                .filter(|thread| this.thread_busy(&thread.id))
                .any(|thread| {
                    let dir = this.engine.workdir(thread);
                    dir.is_ok_and(|dir| Path::new(&dir) == root)
                });
            (!at_work
                && this.git_busy.update(cx, |busy, cx| {
                    cx.notify();
                    busy.insert(root.clone())
                }))
            .then(|| this.git_busy.clone())
        })?;
        let Some(busy) = claimed else {
            return Ok(());
        };
        let (engine, dir) = (engine.clone(), root.clone());
        let pulled = cx
            .background_spawn(async move { engine.auto_pull(&dir) })
            .await;
        release_git(&busy, &root, cx);
        match pulled {
            Ok(true) => this.update(cx, |this, cx| {
                if this.open.as_ref().is_some_and(|open| open.workdir == root) {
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
}
