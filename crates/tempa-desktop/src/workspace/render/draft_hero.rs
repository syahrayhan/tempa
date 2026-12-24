//! A chat without messages: one question in the middle of the window, the
//! composer under it, and the project the answer is about.

use super::*;
use gpui_kit::component::{
    combobox::{Combobox, ComboboxEvent, ComboboxState},
    searchable_list::{SearchableListItem, SearchableVec},
};

/// How far above the middle the composer starts.
pub(super) const LIFT: f32 = 80.;
/// Narrower than this the question and the project take a line each.
const ONE_LINE_W: f32 = 640.;

/// What a line of the project menu does.
#[derive(Clone, PartialEq, Debug)]
enum Choice {
    Project(ProjectId),
    NoProject,
    Add,
}

/// A line of the project menu.
#[derive(Clone, PartialEq)]
struct Pick {
    project: Choice,
    name: SharedString,
    icon: Option<tempa_engine::ProjectIcon>,
}

impl SearchableListItem for Pick {
    type Value = Choice;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.project
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        h_flex()
            .min_w_0()
            .gap_2()
            .child(match self.project {
                Choice::Project(_) => {
                    identity::project_tile(&self.name, self.icon.as_ref(), 16., cx)
                        .into_any_element()
                }
                Choice::NoProject => Icon::new(IconName::SquarePen).small().into_any_element(),
                Choice::Add => Icon::new(IconName::FolderPlus).small().into_any_element(),
            })
            .child(div().min_w_0().truncate().child(self.name.clone()))
    }

    fn matches(&self, query: &str) -> bool {
        self.project != Choice::Add && self.name.to_lowercase().contains(&query.to_lowercase())
    }
}

/// The project menu of the question.
pub(in crate::workspace) struct ProjectPicker {
    menu: Entity<ComboboxState<SearchableVec<Pick>>>,
    listed: Vec<Pick>,
    _picked: Subscription,
}

impl ProjectPicker {
    pub(in crate::workspace) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let menu = cx.new(|cx| {
            ComboboxState::new(SearchableVec::new(Vec::new()), Vec::new(), window, cx)
                .searchable(true)
        });
        let picked = cx.subscribe_in(
            &menu,
            window,
            |this, _, event: &ComboboxEvent<SearchableVec<Pick>>, window, cx| {
                if let ComboboxEvent::Change(picks) = event {
                    // The chat on screen decides what is picked, not the menu.
                    this.project_picker.listed.clear();
                    match picks.first() {
                        Some(Choice::Project(project)) => {
                            this.move_draft_to(&project.clone(), window, cx)
                        }
                        Some(Choice::NoProject) => {
                            if let Some(project) = this.scratch_project() {
                                this.move_draft_to(&project, window, cx)
                            }
                        }
                        Some(Choice::Add) => {
                            let draft = this.open.as_ref().map(|open| open.thread.id.clone());
                            this.open_add_project(draft, window, cx)
                        }
                        None => {}
                    }
                    cx.notify();
                }
            },
        );
        Self {
            menu,
            listed: Vec::new(),
            _picked: picked,
        }
    }
}

impl Workspace {
    /// Whether the chat on screen is still a blank page.
    pub(super) fn is_blank(&self, open: &OpenThread) -> bool {
        open.items.is_empty() && open.running.is_none() && !self.preparing_open()
    }

    /// Lists the projects in the menu, the chat's own first.
    pub(super) fn sync_project_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_ref().filter(|open| self.is_blank(open)) else {
            return;
        };
        let mut picks: Vec<Pick> = self
            .projects
            .iter()
            .filter(|entry| !entry.meta.archived || entry.project.id == open.project.id)
            .filter(|entry| !entry.scratch)
            .map(|entry| Pick {
                project: Choice::Project(entry.project.id.clone()),
                name: entry.project.name.clone().into(),
                icon: entry.meta.icon.clone(),
            })
            .collect();
        let current = if self.engine.is_scratch_project(&open.project) {
            Choice::NoProject
        } else {
            Choice::Project(open.project.id.clone())
        };
        picks.push(Pick {
            project: Choice::NoProject,
            name: tempa_engine::SCRATCH_PROJECT_NAME.into(),
            icon: None,
        });
        picks.sort_by_key(|pick| pick.project != current);
        picks.push(Pick {
            project: Choice::Add,
            name: "Add project".into(),
            icon: None,
        });
        if self.project_picker.listed == picks {
            return;
        }
        let current = [current];
        self.project_picker.listed.clone_from(&picks);
        self.project_picker.menu.update(cx, |menu, cx| {
            menu.set_items(SearchableVec::new(picks), window, cx);
            menu.set_selected_values(&current, window, cx);
        });
    }

    /// Opens a blank chat of another project and takes the message along.
    fn move_draft_to(&mut self, project: &ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        if self.creating {
            return;
        }
        self.moving_draft = self.open.as_ref().map(|open| open.thread.id.clone());
        self.new_thread(project, window, cx);
        if !self.creating {
            self.land_moving_draft(window, cx);
        }
    }

    /// The second half of [`Self::move_draft_to`], once the new chat is open.
    pub(in crate::workspace) fn land_moving_draft(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = self.moving_draft.take() else {
            return;
        };
        let Some(to) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        if from == to {
            return;
        }
        if let Some(mut draft) = self.drafts.remove(&from) {
            // A reply quotes the chat it was made in, so it waits there.
            let left = drafts::ComposerDraft {
                reply: draft.reply.take_if(|reply| reply.thread == from),
                ..Default::default()
            };
            self.persist_composer_draft(&from, &left);
            if !left.is_empty() {
                self.drafts.insert(from.clone(), left);
            }
            let from_dir = self.engine.store().get_thread(&from).ok().flatten();
            if let Some(from_dir) = from_dir.and_then(|thread| self.engine.workdir(&thread).ok())
                && let Some(open) = &self.open
            {
                multi_model::rebase_attachments(&mut draft, &from_dir, &open.workdir);
            }
            if !draft.is_empty() {
                self.recover_draft(&to, draft, window, cx);
            }
        }
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));
    }

    /// The question over the composer of a blank chat. It fills the space
    /// down to where the composer starts; suggestions float over it.
    pub(super) fn render_draft_hero(
        &self,
        open: &OpenThread,
        suggestions: Vec<AnyElement>,
    ) -> AnyElement {
        let width = f32::from(self.chat_area.get() - self.details_inset());
        // Zero before the first layout; wide windows are the common case.
        let one_line = width <= 0. || width >= ONE_LINE_W;
        let name: SharedString = open.project.name.clone().into();
        let scratch = self
            .projects
            .iter()
            .any(|entry| entry.scratch && entry.project.id == open.project.id);
        let size = if one_line { px(30.) } else { px(16.) };
        let picker = Combobox::new(&self.project_picker.menu)
            .appearance(false)
            // The name sits in a sentence, not in a field.
            .h_auto()
            .p_0()
            .border_0()
            .menu_width(px(288.))
            .search_placeholder("Search projects...")
            .empty(|_, cx| {
                div()
                    .py_4()
                    .text_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No matching projects.")
            })
            .render_trigger({
                let name = name.clone();
                move |trigger, _, _| {
                    div()
                        .id("draft-project")
                        .test_support()
                        .max_w(px(420.))
                        .truncate()
                        .text_size(size)
                        .line_height(relative(1.3))
                        .font_medium()
                        .cursor_pointer()
                        .when(trigger.is_open(), |name| name.underline())
                        .hover(|name| name.underline())
                        .child(name.clone())
                }
            });
        let ask = |words: &'static str| {
            div()
                .flex_none()
                .text_size(px(30.))
                .line_height(relative(1.3))
                .child(words)
        };
        div()
            .id("draft-hero")
            .test_support()
            .relative()
            .w_full()
            .max_w(self.chat_max_width())
            .h_full()
            .pb(px(LIFT + 16.))
            .px_6()
            .flex()
            .flex_col()
            .justify_end()
            .items_center()
            .child(if scratch {
                v_flex()
                    .max_w_full()
                    .items_center()
                    .gap_2()
                    .child(ask("What should we work on?"))
                    .child(div().max_w_full().child(picker))
                    .into_any_element()
            } else if one_line {
                h_flex()
                    .max_w_full()
                    .items_center()
                    .child(ask("What should we build in").mr(px(8.)))
                    .child(div().min_w_0().child(picker))
                    .child(ask("?"))
                    .into_any_element()
            } else {
                v_flex()
                    .max_w_full()
                    .items_center()
                    .gap_2()
                    .child(ask("What should we build?").text_size(px(24.)))
                    .child(div().max_w_full().child(picker))
                    .into_any_element()
            })
            .when(!suggestions.is_empty(), |hero| {
                hero.child(
                    v_flex()
                        .absolute()
                        .top_0()
                        .bottom(px(LIFT + 10.))
                        .left_0()
                        .right_0()
                        .px_6()
                        .justify_end()
                        .children(suggestions),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn picking_another_project_takes_the_message_along(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let folders = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let [first, second] = folders.each_ref().map(|folder| {
            let project = engine.add_project(folder.path()).unwrap();
            let thread = engine
                .create_thread(&project.id, "Blank", Isolation::ProjectRoot)
                .unwrap();
            (project.id, thread.id)
        });
        let mut workspace = None;
        let frame = cx.open_window(gpui_kit::size(px(1200.), px(780.)), |w, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), w, cx));
            workspace = Some(entity.clone());
            Root::new(entity, w, app)
        });
        let workspace = workspace.unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, w, app| {
            workspace.update(app, |ws, cx| {
                ws.open_thread(&first.1, w, cx);
                ws.composer
                    .update(cx, |state, cx| state.set_value("Fix the login", w, cx));
            });
            w.render_frame(app);
            assert!(w.try_find("draft-hero").is_some());
            workspace.update(app, |ws, cx| {
                let listed = &ws.project_picker.listed;
                assert_eq!(listed.len(), 4);
                assert_eq!(listed[0].project, Choice::Project(first.0.clone()));
                assert_eq!(listed[2].project, Choice::NoProject);
                assert_eq!(listed[3].project, Choice::Add);
                ws.move_draft_to(&second.0, w, cx);
                let open = ws.open.as_ref().unwrap();
                assert_eq!(open.thread.id, second.1);
                assert_eq!(ws.composer.read(cx).value(), "Fix the login");
                ws.open_thread(&first.1, w, cx);
                assert!(ws.composer.read(cx).value().is_empty());
            });
        })
        .unwrap();
    }
}
