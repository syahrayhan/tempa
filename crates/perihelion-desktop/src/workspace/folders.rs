//! The sidebar's project folders, for chats that are grouped by project: a
//! line to fold each, its first chats, and a dot for what is out of sight.

use perihelion_engine::ProjectMeta;

use super::sidebar::{Entry, Listed, rows};
use super::thread_row::RowKind;
use super::*;

/// How many chats of a folder are listed before "Show more".
const PREVIEW: usize = 6;
const COLLAPSED_KEY: &str = "sidebar_collapsed_projects";

/// The most pressing thing among a folder's chats that are out of sight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Dot {
    NeedsYou,
    Failed,
    Working,
    Done,
}

impl Dot {
    fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "needs you",
            Self::Failed => "failed",
            Self::Working => "working",
            Self::Done => "done",
        }
    }

    fn color(self, cx: &App) -> gpui_kit::Hsla {
        let palette = theme::palette(cx);
        match self {
            Self::NeedsYou => palette.warning,
            Self::Failed => cx.theme().danger,
            Self::Working => palette.info,
            Self::Done => palette.added,
        }
    }
}

/// A project's line in the sidebar.
pub(super) struct Folder<'a> {
    entry: &'a ProjectEntry,
    collapsed: bool,
    /// How many of its chats are out of sight.
    hidden: usize,
    dot: Option<Dot>,
}

impl Folder<'_> {
    pub(super) fn id(&self) -> &ProjectId {
        &self.entry.project.id
    }
}

pub(super) fn folder_key(id: &ProjectId) -> SharedString {
    format!("project-toggle-{id}").into()
}

pub(super) fn more_key(id: &ProjectId) -> SharedString {
    format!("project-more-{id}").into()
}

/// Splits a folder's chats into those listed and those out of sight. The open
/// chat is always listed, and so is all of it when that hides nothing.
fn preview<T: Copy>(chats: Vec<T>, count: usize, is_open: impl Fn(T) -> bool) -> (Vec<T>, Vec<T>) {
    let mut place = 0..;
    chats
        .into_iter()
        .partition(|chat| place.next().is_some_and(|ix| ix < count) || is_open(*chat))
}

impl Workspace {
    /// The active chats below their projects' folders.
    pub(super) fn folder_entries<'a>(&'a self, list: &mut Vec<Entry<'a>>, active: &[Listed<'a>]) {
        let keys: Vec<ProjectKey> = self
            .projects
            .iter()
            .map(|entry| ProjectKey {
                name: entry.project.name.to_lowercase(),
                created_at: entry.project.created_at,
                last_used: entry
                    .threads
                    .iter()
                    .map(|thread| thread.updated_at)
                    .max()
                    .unwrap_or(entry.project.created_at),
                meta: entry.meta.clone(),
            })
            .collect();
        let open = self.open.as_ref().map(|open| &open.thread.id);
        let scope = self.scoped_projects();
        for ix in project_order(&keys, self.settings.project_order) {
            let entry = &self.projects[ix];
            let id = &entry.project.id;
            let chats: Vec<Listed> = active
                .iter()
                .copied()
                .filter(|(_, project)| project.id == *id)
                .collect();
            let hidden = !scope.is_empty() && !scope.iter().any(|scoped| scoped.project.id == *id);
            // An archived project keeps a folder only for its active chats.
            if hidden || (entry.meta.archived && chats.is_empty()) {
                continue;
            }
            let collapsed = self.collapsed_projects.contains(id);
            let count = if collapsed { 0 } else { PREVIEW };
            let whole = !collapsed && self.whole_folders.contains(id);
            let (first, rest) =
                preview(chats.clone(), count, |(thread, _)| Some(&thread.id) == open);
            let can_shrink = whole && !rest.is_empty();
            let (shown, hidden) = if whole {
                (chats, Vec::new())
            } else {
                (first, rest)
            };
            list.push(Entry::Folder(Folder {
                entry,
                collapsed,
                hidden: hidden.len(),
                dot: hidden
                    .iter()
                    .filter_map(|(thread, _)| self.dot(thread))
                    .min(),
            }));
            list.extend(rows(shown, "thread", RowKind::Folder));
            if !collapsed && (can_shrink || !hidden.is_empty()) {
                list.push(Entry::FolderMore(id, hidden.len()));
            }
        }
    }

    fn dot(&self, thread: &Thread) -> Option<Dot> {
        if thread.status == ThreadStatus::Running || self.preparing.contains(&thread.id) {
            return Some(Dot::Working);
        }
        if self.resumes.contains_key(&thread.id) {
            return Some(Dot::NeedsYou);
        }
        if thread.status == ThreadStatus::Failed {
            return Some(Dot::Failed);
        }
        match self.needs_you_reason(thread)? {
            needs_you::DONE_UNSEEN => Some(Dot::Done),
            _ => Some(Dot::NeedsYou),
        }
    }

    /// The folded projects of the last run.
    pub(super) fn load_collapsed(engine: &Engine) -> HashSet<ProjectId> {
        let saved = engine.store().get_setting(COLLAPSED_KEY).ok().flatten();
        saved
            .and_then(|saved| serde_json::from_str(&saved).ok())
            .unwrap_or_default()
    }

    pub(super) fn toggle_project_collapsed(
        &mut self,
        project_id: &ProjectId,
        cx: &mut Context<Self>,
    ) {
        if !self.collapsed_projects.remove(project_id) {
            self.collapsed_projects.insert(project_id.clone());
        }
        let saved = serde_json::to_string(&self.collapsed_projects).expect("a list of ids");
        if let Err(error) = self.engine.store().set_setting(COLLAPSED_KEY, &saved) {
            self.fail("Couldn't remember the folded projects", error);
        }
        cx.notify();
    }

    /// A project's folder: a click folds it, a right click opens its menu.
    pub(super) fn render_folder(
        &self,
        folder: Folder,
        at: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Folder {
            entry,
            collapsed,
            hidden,
            dot,
        } = folder;
        let key = folder_key(&entry.project.id);
        let focus = self.areas.row(&key, at, cx);
        let ring = cx.theme().ring;
        let muted = theme::palette(cx).sidebar_muted;
        let project = entry.project.clone();
        let ProjectMeta { pinned, .. } = entry.meta;
        let (toggle_id, new_id) = (project.id.clone(), project.id.clone());
        let (owner, repos, meta) = (
            cx.entity().downgrade(),
            entry.repos.clone(),
            entry.meta.clone(),
        );
        let label = [
            Some(project.name.clone()),
            dot.map(|dot| dot.label().to_owned()),
            collapsed.then(|| hidden.to_string()),
        ];
        let label = label.into_iter().flatten().collect::<Vec<_>>().join(", ");
        // The button takes the place of the count under the pointer, and
        // while the keyboard is on this line.
        let group = SharedString::from(format!("{key}-line"));
        let held = self.areas.keyboard_row.as_ref() == Some(&key);
        let new_chat = format!("New chat in {}", project.name);
        div()
            .relative()
            .group(group.clone())
            .when(at > 0, |this| this.mt_2())
            .child(
                crate::motion::Row::new(
                    h_flex(),
                    key,
                    theme::palette(cx).row_hover.opacity(0.),
                    theme::palette(cx).row_hover,
                )
                .track_focus(&focus)
                .border_1()
                .border_color(gpui_kit::transparent_black())
                .focus_visible(move |style| style.border_color(ring))
                .w_full()
                .h(px(32.))
                .px(px(9.))
                .gap_2p5()
                .items_center()
                .rounded(cx.theme().radius)
                .cursor_pointer()
                .aria_label(label)
                .aria_expanded(!collapsed)
                .on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.toggle_project_collapsed(&toggle_id, cx)
                    }),
                )
                .child(identity::project_tile(
                    &project.name,
                    self.project_icon(&project.id),
                    16.,
                    cx,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_medium()
                        .text_color(cx.theme().sidebar_foreground.opacity(0.9))
                        .child(project.name.clone()),
                )
                .when(pinned, |this| {
                    this.child(
                        Icon::new(IconName::Pin)
                            .size(px(12.))
                            .flex_none()
                            .text_color(muted),
                    )
                })
                .when_some(dot, |this, dot| {
                    this.child(
                        div()
                            .size(px(6.))
                            .flex_none()
                            .rounded_full()
                            .bg(dot.color(cx)),
                    )
                })
                .child(
                    h_flex()
                        .flex_none()
                        .justify_end()
                        .text_xs()
                        .text_color(muted)
                        .map(|this| match (collapsed && hidden > 0, held) {
                            (true, _) => this.child(hidden.to_string()),
                            (false, true) => this,
                            // Without a count it also gives back its gap.
                            (false, false) => this.ml(px(-10.)),
                        })
                        .when(held, |this| this.invisible().min_w(px(16.)))
                        .group_hover(group.clone(), |this| this.invisible().min_w(px(16.)).ml_0()),
                )
                .child(
                    Icon::new(if collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    })
                    .size(px(12.))
                    .flex_none()
                    .text_color(muted),
                )
                .context_menu(move |menu, window, cx| {
                    Self::project_menu(menu, &owner, &project, &repos, &meta, window, cx)
                }),
            )
            .child(
                h_flex()
                    .absolute()
                    .right(px(24.))
                    .top_0()
                    .h_full()
                    .items_center()
                    // A click on the button must not fold the line below it.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(!held, |this| {
                        this.invisible().group_hover(group, |this| this.visible())
                    })
                    .child(
                        Button::new(SharedString::from(format!("new-in-{new_id}")))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .accessibility_label(new_chat.clone())
                            .tooltip(new_chat)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.new_thread(&new_id, window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_lists_its_first_chats_and_always_the_open_one() {
        let chats = |count| (0..count).collect::<Vec<usize>>();
        assert_eq!(preview(chats(3), 6, |_| false), (chats(3), vec![]));
        assert_eq!(
            preview(chats(8), 6, |_| false),
            (chats(6), vec![6, 7]),
            "the first six"
        );
        assert_eq!(
            preview(chats(8), 6, |chat| chat == 7),
            (vec![0, 1, 2, 3, 4, 5, 7], vec![6])
        );
        assert_eq!(
            preview(chats(3), 0, |chat| chat == 1),
            (vec![1], vec![0, 2]),
            "folded"
        );
    }

    #[gpui_kit::test]
    fn a_long_folder_shows_more_and_less_and_stays_folded_after_a_restart(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;

        let titles = ["1", "2", "3", "4", "5", "6", "7", "8"];
        let (owner, window, ids, _dirs) = window_with_chats(cx, &titles);
        let listed = |cx: &mut gpui_kit::TestAppContext| {
            cx.update(|app| owner.read(app).visible_threads().len())
        };
        let project = cx.update(|app| {
            owner.update(app, |this, cx| {
                this.settings.project_folders = true;
                cx.notify();
                this.projects[0].project.id.clone()
            })
        });
        let click = |cx: &mut gpui_kit::TestAppContext, key: SharedString| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.click(key, app);
            })
            .unwrap();
        };
        // The first chat is open, so it does not add to the six.
        assert_eq!(listed(cx), 6);
        click(cx, more_key(&project));
        assert_eq!(listed(cx), 8);
        click(cx, more_key(&project));
        assert_eq!(listed(cx), 6);

        click(cx, folder_key(&project));
        cx.update(|app| {
            let this = owner.read(app);
            assert_eq!(this.visible_threads(), [ids[0].clone()], "the open one");
            let after_restart = Workspace::load_collapsed(&this.engine);
            assert!(after_restart.contains(&project));
        });

        // The new-chat button is there under the pointer and does not unfold.
        // The open chat is still empty, so the button goes back to it.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| this.open_thread(&ids[3], window, cx));
            window.hover(folder_key(&project), app);
            window.render_frame(app);
            owner.update(app, |this, _| this.panel = Panel::Prs);
            window.click(SharedString::from(format!("new-in-{project}")), app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            let this = owner.read(app);
            assert!(this.panel == Panel::Chat, "back at the empty chat");
            assert!(this.collapsed_projects.contains(&project));
        });
    }

    #[gpui_kit::test]
    fn a_folder_row_takes_a_second_line_only_when_asked_to(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;

        let (owner, window, ids, _dirs) = window_with_chats(cx, &["1", "2"]);
        let key = super::super::sidebar::thread_key("thread", &ids[1]);
        // The branch is hidden until the layout places it.
        let mut layout = perihelion_engine::RowLayout::default();
        let hidden = perihelion_engine::RowLine::Hidden;
        layout.move_item((hidden, 0), (perihelion_engine::RowLine::Bottom, 0));
        let mut height = |two_lines: bool| {
            cx.update(|app| {
                owner.update(app, |this, cx| {
                    this.settings.project_folders = true;
                    this.settings.two_line_folder_rows = two_lines;
                    this.settings.sidebar_row_layout = layout.stored();
                    for thread in &mut this.projects[0].threads {
                        thread.branch = Some("topic".into());
                    }
                    cx.notify();
                })
            });
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.find(key.clone()).bounds().size.height
            })
            .unwrap()
        };
        let one = height(false);
        assert!(height(true) > one, "the branch takes a second line");
    }

    #[gpui_kit::test]
    fn the_dot_tells_the_most_pressing_thing_out_of_sight(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;

        let (owner, _, ids, _dirs) = window_with_chats(cx, &["1", "2", "3", "4", "5"]);
        cx.update(|app| {
            owner.update(app, |this, _| {
                this.settings.project_folders = true;
                let project = this.projects[0].project.id.clone();
                let dot = |this: &Workspace| {
                    let entries = this.sidebar_entries();
                    let folder = entries.into_iter().find_map(|entry| match entry {
                        Entry::Folder(folder) => Some(folder),
                        _ => None,
                    });
                    folder.unwrap().dot
                };
                let set = |this: &mut Workspace, ix: usize, status| {
                    let id = &ids[ix];
                    let threads = &mut this.projects[0].threads;
                    let thread = threads.iter_mut().find(|thread| thread.id == *id);
                    thread.unwrap().status = status;
                };
                set(this, 1, ThreadStatus::Running);
                assert_eq!(dot(this), None, "nothing is out of sight");
                this.collapsed_projects.insert(project);
                assert_eq!(dot(this), Some(Dot::Working));
                this.unseen.insert(ids[2].clone());
                assert_eq!(dot(this), Some(Dot::Working));
                set(this, 3, ThreadStatus::Failed);
                assert_eq!(dot(this), Some(Dot::Failed));
                set(this, 4, ThreadStatus::NeedsApproval);
                assert_eq!(dot(this), Some(Dot::NeedsYou));
            });
        });
    }
}
