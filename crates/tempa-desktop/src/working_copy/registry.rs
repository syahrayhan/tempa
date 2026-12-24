//! Every open working copy, so a git step can first write what is still unsaved.

use std::path::Path;
use std::time::Duration;

use gpui_kit::{App, AppContext as _, Context, Global, Task, WeakEntity};

use super::{FileKey, WorkingCopy};

#[derive(Default)]
pub(crate) struct Copies(Vec<(FileKey, WeakEntity<WorkingCopy>)>);

impl Global for Copies {}

pub(super) fn register(key: &FileKey, cx: &mut Context<WorkingCopy>) {
    let entry = (key.clone(), cx.weak_entity());
    let copies = cx.default_global::<Copies>();
    copies.0.retain(|(_, copy)| copy.upgrade().is_some());
    copies.0.push(entry);
}

/// Whether a file at or below `path` has text that is not on disk, in any editor.
pub(crate) fn unsaved_below(path: &Path, cx: &App) -> bool {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let path = canonical(path);
    cx.try_global::<Copies>()
        .into_iter()
        .flat_map(|copies| &copies.0)
        .filter(|(key, _)| canonical(&key.root.join(&key.path)).starts_with(&path))
        .filter_map(|(_, copy)| copy.upgrade())
        .any(|copy| {
            let copy = copy.read(cx);
            copy.dirty || copy.saving
        })
}

/// Saves every unsaved editor of files under `worktree`. The error names a file whose text
/// is not on disk, so the caller must not commit.
pub(crate) fn save_pending(worktree: &Path, cx: &mut App) -> Task<Result<(), String>> {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let worktree = canonical(worktree);
    let copies: Vec<_> = cx
        .try_global::<Copies>()
        .into_iter()
        .flat_map(|copies| &copies.0)
        .filter(|(key, _)| canonical(&key.root.join(&key.path)).starts_with(&worktree))
        .filter_map(|(key, copy)| Some((key.path.clone(), copy.upgrade()?)))
        .collect();
    for (_, copy) in &copies {
        copy.update(cx, |copy, cx| copy.save(cx));
    }
    cx.spawn(async move |cx| {
        for (path, copy) in copies {
            loop {
                let (dirty, saving, conflict, error) = cx.read_entity(&copy, |copy, _| {
                    (copy.dirty, copy.saving, copy.conflict, copy.error.clone())
                });
                if conflict {
                    return Err(format!(
                        "{path} changed on disk while you were editing it. Resolve that first."
                    ));
                }
                if !saving {
                    if !dirty {
                        break;
                    }
                    if let Some(error) = error {
                        return Err(format!("Your edits to {path} are not saved: {error}"));
                    }
                    // Typed while the last save ran.
                    cx.update_entity(&copy, |copy, cx| copy.save(cx));
                }
                cx.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
            }
        }
        Ok(())
    })
}
