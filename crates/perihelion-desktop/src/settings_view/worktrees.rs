//! How new worktrees are made: submodules, where they go and how their files
//! are written. Names and wording follow T3 Code's.

use super::{Look, SettingsView, managed_note, setting_row};
use crate::motion::Button;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, AppContext as _, Context, ParentElement as _, PathPromptOptions, Styled as _,
};
use perihelion_engine::Submodules;

impl SettingsView {
    pub(super) fn new_worktree_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let choices: Vec<_> = std::iter::once(("Default", None))
            .chain(Submodules::ALL.map(|mode| (mode.label(), Some(mode))))
            .collect();
        let submodules = self.segmented(
            "submodules",
            "Submodules",
            &choices,
            self.settings.worktree_submodules,
            |this, mode, _, cx| this.set(cx, |s| s.worktree_submodules = mode),
            cx,
        );
        let chosen = self.settings.worktrees_dir.clone();
        let locked = self.locked_by(&["worktrees_dir"]);
        let location = h_flex()
            .gap_2()
            .child(
                Button::new("worktree-location")
                    .outline()
                    .small()
                    .label("Choose folder…")
                    .disabled(locked.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.pick_worktrees_dir(cx))),
            )
            .child(
                Button::new("worktree-location-reset")
                    .ghost()
                    .small()
                    .label("Reset")
                    .accessibility_label("Reset worktree location")
                    .disabled(chosen.is_empty() || locked.is_some())
                    .on_click(
                        cx.listener(|this, _, _, cx| this.set(cx, |s| s.worktrees_dir.clear())),
                    ),
            );
        let place = if chosen.is_empty() {
            "In Perihelion's data folder".to_owned()
        } else {
            chosen
        };
        let mut rows = vec![
            setting_row(
                look,
                "Worktree location",
                Some(format!("{place}. Worktrees that exist stay where they are.").into()),
                managed_note(locked, location),
            ),
            setting_row(
                look,
                "Submodules",
                Some("How new worktrees fill git submodules. Default follows the repository's perihelion.json, then Recursive.".into()),
                submodules,
            ),
        ];
        if cfg!(target_os = "macos") {
            rows.push(self.switch_row(
                look,
                "fast-worktree-checkout",
                "Fast worktree checkout",
                "Clone unchanged files from the project's checkout copy-on-write (APFS). Sparse checkouts and repositories with filters check out as usual.",
                self.settings.fast_worktree_checkout,
                |s, v| s.fast_worktree_checkout = v,
                cx,
            ));
        }
        rows
    }

    fn pick_worktrees_dir(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Use for worktrees".into()),
        });
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let input = path.to_string_lossy().into_owned();
            let checked = cx
                .background_spawn(async move { engine.check_worktrees_dir(&input) })
                .await;
            let _ = this.update(cx, |this, cx| match checked {
                Ok(dir) => {
                    let dir = dir.map(|dir| dir.to_string_lossy().into_owned());
                    this.set(cx, |s| s.worktrees_dir = dir.unwrap_or_default());
                }
                Err(error) => {
                    this.notice = Some(error.to_string().into());
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
