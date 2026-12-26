//! A chat without messages: one question in the middle of the window, the
//! composer under it, and the project the answer is about, as in T3 Code.

use super::*;
use gpui_kit::component::{
    combobox::{Combobox, ComboboxEvent, ComboboxState},
    searchable_list::{SearchableListItem, SearchableVec},
};
use gpui_kit::{Font, FontWeight, TextRun};

/// How far above the middle the composer starts.
pub(super) const LIFT: f32 = 80.;
/// In a narrower window the question and the project take a line each.
const ONE_LINE_W: f32 = 1024.;
/// The size of the question.
const ASK: f32 = 30.;
/// The space between the question and the project after it.
const WORD_GAP: f32 = 8.;
/// The space left and right of the question.
const SIDE: f32 = 24.;
/// What the menu's trigger adds after the name: a gap and its border.
const TRIGGER_END: f32 = 5.;

/// What a line of the project menu does.
#[derive(Clone, PartialEq, Debug)]
enum Choice {
    Project(ProjectId),
    Add,
}

/// A line of the project menu.
#[derive(Clone, PartialEq)]
struct Pick {
    project: Choice,
    name: SharedString,
    icon: Option<perihelion_engine::ProjectIcon>,
    pinned: bool,
    owner: WeakEntity<Workspace>,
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
        let pin = match &self.project {
            Choice::Project(id) => {
                let (id, pinned, owner) = (id.clone(), self.pinned, self.owner.clone());
                Some(
                    project_filter::pin_button(
                        SharedString::from(format!("draft-pin-{id}")),
                        &self.name,
                        pinned,
                        pinned,
                    )
                    .group_hover("draft-pick", |pin| pin.visible())
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let _ =
                            owner.update(cx, |this, cx| this.set_project_pinned(&id, !pinned, cx));
                    }),
                )
            }
            Choice::Add => None,
        };
        h_flex()
            .group("draft-pick")
            .w_full()
            .min_w_0()
            .gap_2()
            .child(match self.project {
                Choice::Project(_) => {
                    identity::project_tile(&self.name, self.icon.as_ref(), 16., cx)
                        .into_any_element()
                }
                Choice::Add => Icon::new(IconName::FolderPlus).small().into_any_element(),
            })
            .child(div().flex_1().min_w_0().truncate().child(self.name.clone()))
            .children(pin)
    }

    fn matches(&self, query: &str) -> bool {
        self.project != Choice::Add && self.name.to_lowercase().contains(&query.to_lowercase())
    }
}

/// The project menu of the question.
pub(in crate::workspace) struct ProjectPicker {
    menu: Entity<ComboboxState<SearchableVec<Pick>>>,
    listed: Vec<Pick>,
    /// Whether the question and the project's name fit on one line.
    one_line: bool,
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
            one_line: true,
            _picked: picked,
        }
    }
}

impl Workspace {
    /// Whether the chat on screen is still a blank page.
    pub(super) fn is_blank(&self, open: &OpenThread) -> bool {
        open.items.is_empty() && open.running.is_none() && !self.preparing_open()
    }

    /// Lists the projects in the menu, the chat's own first, and measures the
    /// question.
    pub(super) fn sync_project_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.as_ref().filter(|open| self.is_blank(open)) else {
            return;
        };
        let one_line = self.question_fits(&open.project.name, window, cx);
        let mut picks: Vec<Pick> = self
            .projects
            .iter()
            .filter(|entry| !entry.meta.archived || entry.project.id == open.project.id)
            .filter(|entry| !entry.scratch)
            .map(|entry| Pick {
                project: Choice::Project(entry.project.id.clone()),
                name: entry.project.name.clone().into(),
                icon: entry.meta.icon.clone(),
                pinned: entry.meta.pinned,
                owner: cx.weak_entity(),
            })
            .collect();
        let current = Choice::Project(open.project.id.clone());
        picks.sort_by_key(|pick| pick.project != current);
        picks.push(Pick {
            project: Choice::Add,
            name: "Add project".into(),
            icon: None,
            pinned: false,
            owner: cx.weak_entity(),
        });
        self.project_picker.one_line = one_line;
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

    /// Whether "What should we build in <project>?" fits beside the details.
    fn question_fits(&self, project: &str, window: &Window, cx: &App) -> bool {
        // Zero before the first layout; wide windows are the common case.
        let room = Some(self.chat_area.get() - self.details_inset())
            .filter(|room| *room > px(0.))
            .map_or(self.chat_max_width(), |room| {
                room.min(self.chat_max_width())
            });
        let measure = |text: String, weight: FontWeight| {
            let run = TextRun {
                len: text.len(),
                font: Font {
                    weight,
                    ..gpui_kit::font(cx.theme().font_family.clone())
                },
                color: cx.theme().foreground,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let text = SharedString::from(text.replace('\n', " "));
            window
                .text_system()
                .shape_line(text, px(ASK), &[run], None)
                .width
        };
        window.viewport_size().width >= px(ONE_LINE_W)
            && measure("What should we build in?".into(), FontWeight::NORMAL)
                + measure(project.into(), FontWeight::MEDIUM)
                + px(WORD_GAP)
                <= room - px(2. * SIDE)
    }

    /// Takes the message to a chat that belongs to no project.
    fn start_without_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self.scratch_project() {
            self.move_draft_to(&project, window, cx)
        }
    }

    /// Opens a blank chat of another project and takes the message along.
    fn move_draft_to(&mut self, project: &ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        let there = |open: &OpenThread| open.project.id == *project;
        if self.creating || self.open.as_ref().is_some_and(there) {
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
        self.hand_draft_on(&from, &to, window, cx);
        if self.panel == Panel::Chat {
            self.composer
                .update(cx, |state, cx| state.focus(window, cx));
        }
    }

    /// Gives the draft of the chat `from`, which is not on screen, to `to`.
    pub(in crate::workspace) fn hand_draft_on(
        &mut self,
        from: &ThreadId,
        to: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_dictation(from, to);
        let Some(mut draft) = self.drafts.remove(from) else {
            return;
        };
        // A reply quotes the chat it was made in, so it waits there.
        let left = drafts::ComposerDraft {
            reply: draft.reply.take_if(|reply| reply.thread == *from),
            ..Default::default()
        };
        if !left.is_empty() {
            self.drafts.insert(from.clone(), left.clone());
        }
        let folder = |id| {
            let thread = self.engine.store().get_thread(id).ok().flatten()?;
            self.engine.workdir(&thread).ok()
        };
        if let (Some(from_dir), Some(to_dir)) = (folder(from), folder(to)) {
            multi_model::rebase_attachments(&mut draft, &from_dir, &to_dir);
        }
        if !draft.is_empty() {
            self.recover_draft(to, draft, window, cx);
        }
        // Written last: the old row lets go of the files once the new one
        // holds them.
        self.persist_composer_draft(from, &left);
    }

    /// The question over the composer of a blank chat. It fills the space
    /// down to where the composer starts; suggestions float over it.
    pub(super) fn render_draft_hero(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let one_line = self.project_picker.one_line;
        let name: SharedString = open.project.name.clone().into();
        let scratch = self
            .projects
            .iter()
            .any(|entry| entry.scratch && entry.project.id == open.project.id);
        let size = px(match (scratch, one_line) {
            (true, _) => 14.,
            (false, true) => ASK,
            (false, false) => 16.,
        });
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
                .text_size(px(ASK))
                .line_height(relative(1.3))
                .child(words)
        };
        // The line under the question.
        let below = |line: AnyElement| {
            h_flex()
                .h_6()
                .max_w_full()
                .justify_center()
                .text_sm()
                .child(line)
        };
        let without_project = Button::new("draft-without-project")
            .text()
            .text_color(cx.theme().muted_foreground)
            .font_medium()
            .label("or start without a project")
            .tooltip_with_action(
                "New chat without a project",
                &NewScratchChat,
                Some(KEY_CONTEXT),
            )
            .on_click(cx.listener(|this, _, window, cx| this.start_without_project(window, cx)));
        div()
            .id("draft-hero")
            .test_support()
            .relative()
            .w_full()
            .max_w(self.chat_max_width())
            .h_full()
            // In a low window the lines never lie over what is above them.
            .overflow_hidden()
            .pb(px(LIFT + 16.))
            .px(px(SIDE))
            .flex()
            .flex_col()
            .justify_end()
            .items_center()
            .gap_2()
            .map(|hero| {
                let picker = div().min_w_0().max_w_full().child(picker);
                if scratch && self.is_triage_draft() {
                    hero.child(ask("What went wrong?"))
                        .child(below(self.render_triage_line(cx)))
                } else if scratch {
                    hero.child(ask("What should we work on?"))
                        .child(below(picker.into_any_element()))
                } else if one_line {
                    hero.child(
                        h_flex()
                            .max_w_full()
                            .child(ask("What should we build in").mr(px(WORD_GAP)))
                            .child(picker)
                            .child(ask("?").ml(px(-TRIGGER_END))),
                    )
                    .child(below(without_project.into_any_element()))
                } else {
                    hero.child(ask("What should we build?"))
                        .child(picker)
                        .child(below(without_project.into_any_element()))
                }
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
                .create_thread(&project.id, UNTITLED, Isolation::ProjectRoot)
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
                assert_eq!(listed.len(), 3);
                assert_eq!(listed[0].project, Choice::Project(first.0.clone()));
                assert_eq!(listed[2].project, Choice::Add);
                ws.move_draft_to(&second.0, w, cx);
                let open = ws.open.as_ref().unwrap();
                assert_eq!(open.thread.id, second.1);
                assert_eq!(ws.composer.read(cx).value(), "Fix the login");
                // The project it is in already takes it nowhere.
                ws.move_draft_to(&second.0, w, cx);
                assert!(!ws.creating);
                assert_eq!(ws.open.as_ref().unwrap().thread.id, second.1);
                ws.open_thread(&first.1, w, cx);
                assert!(ws.composer.read(cx).value().is_empty());
            });
        })
        .unwrap();
    }
}
