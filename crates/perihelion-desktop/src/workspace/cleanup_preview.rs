//! A cleanup started by hand shows what it would delete, and how big that is,
//! before anything goes.

use super::*;
use crate::settings_view::format_bytes;
use gpui_kit::component::dialog::DialogButtonProps;
use perihelion_core::now_ms;
use perihelion_engine::{CleanupPlan, CleanupScope};
use std::collections::HashSet;

/// Worktrees named one by one in the question; the rest are counted.
const NAMED: usize = 12;

struct Preview {
    worktrees: Vec<String>,
    dirs: HashSet<PathBuf>,
    bytes: u64,
    /// Old captures and logs, and what they take.
    files: (Vec<PathBuf>, u64),
}

fn line(name: &str, title: Option<&str>, rule: &str, bytes: u64) -> String {
    let title = title.map(|title| format!("{title} · ")).unwrap_or_default();
    format!("{name} ({}) — {title}{rule}", format_bytes(bytes))
}

impl Preview {
    fn text(&self) -> String {
        let mut lines: Vec<String> = self.worktrees.iter().take(NAMED).cloned().collect();
        if let Some(more) = self.worktrees.len().checked_sub(NAMED).filter(|n| *n > 0) {
            lines.push(format!("…and {more} more."));
        }
        let (count, bytes) = (self.files.0.len(), self.files.1);
        if count > 0 {
            lines.push(format!(
                "{count} old capture and log file(s) ({}).",
                format_bytes(bytes)
            ));
        }
        if !self.dirs.is_empty() {
            lines.push("Branches and chats are kept.".to_owned());
        }
        lines.join("\n")
    }
}

impl Workspace {
    /// Plans the cleanup off the UI thread and asks before it runs. With
    /// nothing to delete it runs at once, to report what it kept and why.
    pub(super) fn preview_cleanup(
        &mut self,
        scope: CleanupScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        let in_use = self.folders_in_use(cx);
        cx.spawn_in(window, async move |this, cx| {
            let preview = cx
                .background_spawn(async move {
                    let now = now_ms();
                    let CleanupPlan { candidates, .. } =
                        engine.plan_cleanup(scope, &in_use, now, &perihelion_git::current_pr)?;
                    let mut preview = Preview {
                        worktrees: Vec::new(),
                        dirs: HashSet::new(),
                        bytes: 0,
                        files: match scope {
                            CleanupScope::Rules => engine.old_file_preview(&in_use, now)?,
                            CleanupScope::Unused => (Vec::new(), 0),
                        },
                    };
                    for candidate in candidates {
                        let bytes = candidate.bytes();
                        let name = candidate.dirs[0]
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        preview.worktrees.push(line(
                            &name,
                            candidate.thread_title.as_deref(),
                            candidate.rule,
                            bytes,
                        ));
                        preview.bytes += bytes;
                        preview.dirs.insert(candidate.dirs[0].clone());
                    }
                    Ok::<_, perihelion_engine::Error>(preview)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match preview {
                Ok(preview) if preview.dirs.is_empty() && preview.files.0.is_empty() => {
                    this.run_cleanup(scope, Some(preview.dirs), cx);
                }
                Ok(preview) => this.confirm_cleanup(scope, preview, window, cx),
                Err(error) => this.show_cleanup(Err(error.to_string()), cx),
            });
        })
        .detach();
    }

    fn confirm_cleanup(
        &mut self,
        scope: CleanupScope,
        preview: Preview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = format!(
            "Delete {} worktree(s), {}?",
            preview.dirs.len(),
            format_bytes(preview.bytes + preview.files.1)
        );
        let text = preview.text();
        // Worktrees and files alike: nothing but what was shown goes.
        let mut dirs = preview.dirs;
        dirs.extend(preview.files.0);
        let owner = cx.weak_entity();
        crate::motion::alert(window, cx, move |alert, _, _| {
            let (ok, cancel, dirs) = (owner.clone(), owner.clone(), dirs.clone());
            alert
                .title(title.clone())
                .description(text.clone())
                .button_props(
                    DialogButtonProps::default()
                        .ok_text("Delete")
                        .ok_variant(ButtonVariant::Danger)
                        .show_cancel(true),
                )
                .on_ok(move |_, _, cx| {
                    let _ = ok.update(cx, |this, cx| {
                        this.run_cleanup(scope, Some(dirs.clone()), cx)
                    });
                    true
                })
                .on_cancel(move |_, _, cx| {
                    let _ = cancel.update(cx, |this, cx| {
                        if let Some((view, _)) = &this.settings_view {
                            view.update(cx, |view, cx| view.cleanup_cancelled(cx));
                        }
                    });
                    true
                })
        });
    }

    pub(super) fn show_cleanup(
        &mut self,
        result: Result<perihelion_engine::CleanupReport, String>,
        cx: &mut Context<Self>,
    ) {
        if let Some((view, _)) = &self.settings_view {
            view.update(cx, |view, cx| view.show_cleanup(result, cx));
        } else if let Err(error) = result {
            log::warn!("storage cleanup failed: {error}");
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::{Root, WindowExt as _};
    use gpui_kit::{TestAppContext, px, size};

    #[test]
    fn a_long_list_is_counted() {
        let preview = Preview {
            worktrees: (0..NAMED + 2).map(|n| format!("w{n}")).collect(),
            dirs: HashSet::from([PathBuf::from("/w")]),
            bytes: 1,
            files: (vec![PathBuf::new(); 3], 2048),
        };
        let text = preview.text();
        assert!(text.contains("…and 2 more."), "{text}");
        assert!(text.contains("3 old capture and log file(s)"), "{text}");
    }

    #[gpui_kit::test]
    fn a_cleanup_by_hand_asks_before_anything_goes(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let mut settings = engine.settings().unwrap();
        settings.cleanup.artifacts_after_days = Some(1);
        engine.save_settings(&settings).unwrap();
        let capture = data.path().join("screenshots/old.png");
        std::fs::create_dir_all(capture.parent().unwrap()).unwrap();
        std::fs::write(&capture, "png").unwrap();
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86_400);
        std::fs::File::options()
            .write(true)
            .open(&capture)
            .unwrap()
            .set_modified(past)
            .unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let window = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(engine.clone(), data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.preview_cleanup(CleanupScope::Rules, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            assert!(window.has_active_dialog(app), "it asks first");
            assert!(capture.exists());
        })
        .unwrap();
    }
}
