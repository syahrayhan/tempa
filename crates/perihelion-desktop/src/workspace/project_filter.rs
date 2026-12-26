//! Which projects the sidebar lists: the menu in its header and the chip under
//! it, as in T3 Code.

use super::header::icon_button;
use super::*;
use crate::find_bar::menu_search;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{ElementExt as _, button::ButtonCustomVariant, popover::Popover};
use gpui_kit::{ClickEvent, Hsla, KeyDownEvent, MouseDownEvent, Point};

const SCOPE_KEY: &str = "sidebar_project_scope";
/// The height of a row's buttons, which every row keeps room for.
const ACTION: f32 = 24.;

/// A line of the menu.
#[derive(Clone, PartialEq, Debug)]
enum Row {
    Add,
    All,
    Project(ProjectId),
    /// Not to pick, only to open its own menu.
    Archived(ProjectId),
}

pub(super) struct ProjectFilter {
    /// The projects picked; none lists the chats of them all. An archived or
    /// removed one stays in here and does not count.
    scope: Vec<ProjectId>,
    open: bool,
    highlight: usize,
    /// The projects as the menu found them: a pin moves no row under the
    /// pointer.
    order: Vec<ProjectId>,
    search: Entity<InputState>,
    focus: gpui_kit::FocusHandle,
    scroll: ScrollHandle,
    /// Where the highlighted row is, for a menu opened by key.
    row_at: Rc<Cell<Point<Pixels>>>,
    _searched: Subscription,
}

impl ProjectFilter {
    pub(super) fn new(engine: &Engine, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search projects..."));
        let searched = cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.project_filter.highlight = 0;
                this.project_filter.scroll.scroll_to_item(0);
                cx.notify();
            }
        });
        let saved = engine.store().get_setting(SCOPE_KEY).ok().flatten();
        Self {
            scope: saved
                .and_then(|saved| serde_json::from_str(&saved).ok())
                .unwrap_or_default(),
            open: false,
            highlight: 0,
            order: Vec::new(),
            search,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            row_at: Rc::default(),
            _searched: searched,
        }
    }
}

/// A project's pin in a list of projects: always there on a pinned one, else
/// only while `active`.
pub(super) fn pin_button(
    id: impl Into<gpui_kit::ElementId>,
    name: &str,
    pinned: bool,
    active: bool,
) -> Button {
    let name = format!("{} {name}", if pinned { "Unpin" } else { "Pin" });
    let icon = |icon| div().child(Icon::new(icon).size(px(14.)));
    Button::new(id)
        .ghost()
        .xsmall()
        .size(px(ACTION))
        .when(!pinned && !active, |button| button.invisible())
        .accessibility_label(name.clone())
        .tooltip_with_action(name, &PinThread, Some(KEY_CONTEXT))
        .child(
            div()
                .group("pin")
                .size(px(14.))
                .relative()
                .child(
                    icon(IconName::Pin)
                        .when(pinned, |pin| pin.group_hover("pin", |pin| pin.invisible())),
                )
                .when(pinned, |both| {
                    both.child(
                        icon(IconName::PinOff)
                            .absolute()
                            .top_0()
                            .left_0()
                            .invisible()
                            .group_hover("pin", |off| off.visible()),
                    )
                }),
        )
}

impl Workspace {
    /// The projects the sidebar is filtered to, none when it lists them all.
    pub(super) fn scoped_projects(&self) -> Vec<&ProjectEntry> {
        self.projects
            .iter()
            .filter(|entry| {
                !entry.meta.archived && self.project_filter.scope.contains(&entry.project.id)
            })
            .collect()
    }

    /// The scope without the projects that don't count, which a pick leaves behind.
    fn counted_scope(&self) -> Vec<ProjectId> {
        let scoped = self.scoped_projects().into_iter();
        scoped.map(|entry| entry.project.id.clone()).collect()
    }

    pub(super) fn set_project_scope(&mut self, scope: Vec<ProjectId>, cx: &mut Context<Self>) {
        let saved = serde_json::to_string(&scope).expect("a list of ids");
        self.project_filter.scope = scope;
        if let Err(error) = self.engine.store().set_setting(SCOPE_KEY, &saved) {
            self.fail("Couldn't remember the project filter", error);
        }
        self.areas.list_scroll.set_offset(Point::default());
        self.refresh_sidebar_search();
        cx.notify();
    }

    fn toggle_project_scope(&mut self, project: &ProjectId, cx: &mut Context<Self>) {
        let mut scope = self.counted_scope();
        match scope.iter().position(|id| id == project) {
            Some(ix) => drop(scope.remove(ix)),
            None => scope.push(project.clone()),
        }
        self.set_project_scope(scope, cx);
    }

    /// Adds the project of a chat opened from elsewhere to a filter that hides
    /// it. A chat of an archived project can't be added, so all of them show.
    pub(super) fn widen_project_scope(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let id = &open.project.id;
        let scoped = self.scoped_projects();
        if scoped.is_empty()
            || scoped.iter().any(|entry| entry.project.id == *id)
            || self.is_unsent(&open.thread)
        {
            return;
        }
        let listed = self
            .projects
            .iter()
            .any(|entry| entry.project.id == *id && !entry.meta.archived);
        let scope = if listed {
            let mut scope = self.counted_scope();
            scope.push(id.clone());
            scope
        } else {
            Vec::new()
        };
        self.set_project_scope(scope, cx);
    }

    fn filter_entry(&self, id: &ProjectId) -> Option<&ProjectEntry> {
        self.projects.iter().find(|entry| entry.project.id == *id)
    }

    fn filter_rows(&self, cx: &App) -> Vec<Row> {
        let typed = self.project_filter.search.read(cx).value();
        let query = typed.trim().to_lowercase();
        let mut rows = if query.is_empty() {
            vec![Row::Add, Row::All]
        } else {
            Vec::new()
        };
        let found = || {
            let order = self.project_filter.order.iter();
            order
                .filter_map(|id| self.filter_entry(id))
                .filter(|entry| entry.project.name.to_lowercase().contains(&query))
        };
        rows.extend(
            found()
                .filter(|entry| !entry.meta.archived)
                .map(|entry| Row::Project(entry.project.id.clone())),
        );
        // shortcut: the only way back for an archived project; drop these rows
        // once Settings lists the projects.
        rows.extend(
            found()
                .filter(|entry| entry.meta.archived)
                .map(|entry| Row::Archived(entry.project.id.clone())),
        );
        rows
    }

    fn toggle_project_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_filter.open {
            return self.close_project_filter(window, cx);
        }
        let order = self.projects.iter().map(|entry| entry.project.id.clone());
        self.project_filter.order = order.collect();
        self.project_filter.open = true;
        self.project_filter.search.update(cx, |state, cx| {
            state.set_value("", window, cx);
            state.focus(window, cx);
        });
        let first = self
            .scoped_projects()
            .first()
            .map(|entry| Row::Project(entry.project.id.clone()))
            .unwrap_or(Row::All);
        let at = self.filter_rows(cx).iter().position(|row| *row == first);
        self.project_filter.highlight = at.unwrap_or(0);
        self.project_filter
            .scroll
            .scroll_to_item(self.project_filter.highlight);
        cx.notify();
    }

    fn close_project_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.project_filter.open) {
            self.areas.sidebar.focus(window, cx);
            cx.notify();
        }
    }

    /// `several` adds the project to the ones picked, or takes it out, and
    /// keeps the menu open.
    fn pick_filter_row(
        &mut self,
        row: Row,
        several: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if several && let Row::Project(id) = &row {
            return self.toggle_project_scope(id, cx);
        }
        self.close_project_filter(window, cx);
        match row {
            Row::Add => self.open_add_project(None, window, cx),
            Row::All => self.set_project_scope(Vec::new(), cx),
            Row::Project(id) => self.set_project_scope(vec![id], cx),
            Row::Archived(id) => {
                self.open_project_menu(&id, self.project_filter.row_at.get(), window, cx)
            }
        }
    }

    /// A project's own menu, in the place of this one.
    fn open_project_menu(
        &mut self,
        id: &ProjectId,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.filter_entry(id) else {
            return;
        };
        let (project, repos, meta) = (
            entry.project.clone(),
            entry.repos.clone(),
            entry.meta.clone(),
        );
        self.close_project_filter(window, cx);
        let owner = cx.weak_entity();
        let menu = PopupMenu::build(window, cx, move |menu, window, cx| {
            Self::project_menu(menu, &owner, &project, &repos, &meta, window, cx)
        });
        self.show_menu(menu, at, window, cx);
    }

    fn pin_filter_row(&mut self, id: &ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pinned) = self.filter_entry(id).map(|entry| entry.meta.pinned) else {
            return;
        };
        self.set_project_pinned(id, !pinned, cx);
        // A click on the button took the focus from the box.
        self.project_filter
            .search
            .update(cx, |state, cx| state.focus(window, cx));
    }

    fn filter_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let search = self.project_filter.search.clone();
        if search.read(cx).is_composing() {
            return;
        }
        // Enter on a row's own button presses that button.
        let on_button = !search.focus_handle(cx).is_focused(window)
            && !self.project_filter.focus.is_focused(window);
        let mut rows = self.filter_rows(cx);
        let count = rows.len();
        let at = self.project_filter.highlight.min(count.saturating_sub(1));
        let shift = event.keystroke.modifiers.shift;
        match event.keystroke.key.as_str() {
            key @ ("up" | "down") if count > 0 => {
                let step = if key == "up" { count - 1 } else { 1 };
                self.project_filter.highlight = (at + step) % count;
                self.project_filter
                    .scroll
                    .scroll_to_item(self.project_filter.highlight);
                // The button that had the focus goes with the highlight.
                search.update(cx, |state, cx| state.focus(window, cx));
            }
            "enter" if on_button => return,
            "enter" if count > 0 => {
                self.pick_filter_row(rows.swap_remove(at), shift, window, cx);
            }
            "f10" if shift => {
                if let Some(Row::Project(id) | Row::Archived(id)) = rows.get(at) {
                    self.open_project_menu(id, self.project_filter.row_at.get(), window, cx);
                }
            }
            "escape" => self.close_project_filter(window, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn render_filter_row(&self, ix: usize, row: Row, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let lit = ix == self.project_filter.highlight;
        let scoped = self.scoped_projects();
        let entry = match &row {
            Row::Project(id) | Row::Archived(id) => self.filter_entry(id),
            _ => None,
        };
        let (name, checked) = match (&row, entry) {
            (Row::Add, _) => ("Add project".into(), false),
            (Row::Project(id), Some(entry)) => (
                entry.project.name.clone(),
                scoped.iter().any(|scoped| scoped.project.id == *id),
            ),
            (Row::Archived(_), Some(entry)) => (entry.project.name.clone(), false),
            _ => ("All projects".into(), scoped.is_empty()),
        };
        let glyph = |icon| Icon::new(icon).size(px(16.)).into_any_element();
        let icon = match (&row, entry) {
            (Row::Add, _) => glyph(IconName::FolderPlus),
            (_, Some(entry)) => {
                identity::project_tile(&name, entry.meta.icon.as_ref(), 16., cx).into_any_element()
            }
            _ => glyph(IconName::Folder),
        };
        let icon = div()
            .relative()
            .flex_none()
            .child(icon)
            .when(checked, |icon| {
                icon.child(
                    div()
                        .absolute()
                        .right(px(-4.))
                        .bottom(px(-4.))
                        .size(px(12.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_2()
                        .border_color(cx.theme().popover)
                        .bg(cx.theme().primary)
                        .text_color(cx.theme().primary_foreground)
                        .child(Icon::new(IconName::Check).size(px(7.))),
                )
            });
        let id = entry.map(|entry| entry.project.id.clone());
        let archived = matches!(row, Row::Archived(_));
        let settings = id.clone().map(|id| {
            let label = format!("Project settings for {name}");
            Button::new(("project-filter-settings", ix))
                .ghost()
                .xsmall()
                .size(px(ACTION))
                .icon(Icon::new(IconName::Settings).size(px(14.)))
                .when(!lit, |button| button.invisible())
                .accessibility_label(label.clone())
                .tooltip(label)
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_project_menu(&id, event.position(), window, cx);
                }))
        });
        let pin = id.clone().filter(|_| !archived).map(|id| {
            let pinned = entry.is_some_and(|entry| entry.meta.pinned);
            pin_button(("project-filter-pin", ix), &name, pinned, lit).on_click(cx.listener(
                move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.pin_filter_row(&id, window, cx);
                },
            ))
        });
        let row_at = self.project_filter.row_at.clone();
        h_flex()
            .id(("project-filter-row", ix))
            .test_support()
            .role(gpui_kit::Role::ListBoxOption)
            .aria_label(name.clone())
            .aria_selected(checked)
            .w_full()
            .flex_none()
            .px_2()
            .py_0p5()
            .gap_2()
            .rounded(cx.theme().radius)
            .text_sm()
            .cursor_pointer()
            .when(archived, |line| line.text_color(muted))
            .when(lit, |line| {
                line.bg(cx.theme().accent)
                    .on_prepaint(move |bounds, _, _| row_at.set(bounds.bottom_left()))
            })
            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                if *over && this.project_filter.highlight != ix {
                    this.project_filter.highlight = ix;
                    cx.notify();
                }
            }))
            .when_some(id, |line, id| {
                line.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_project_menu(&id, event.position, window, cx);
                    }),
                )
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.pick_filter_row(row.clone(), event.modifiers().shift, window, cx)
            }))
            .child(icon)
            .child(div().flex_1().min_w_0().truncate().child(name))
            .when(archived, |line| {
                line.child(div().flex_none().text_xs().child("Archived"))
            })
            .child(
                h_flex()
                    .flex_none()
                    .h(px(ACTION))
                    .children(settings)
                    .children(pin),
            )
            .into_any_element()
    }

    fn render_filter_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.filter_rows(cx);
        let empty = rows.is_empty();
        let rows: Vec<_> = rows
            .into_iter()
            .enumerate()
            .map(|(ix, row)| self.render_filter_row(ix, row, cx))
            .collect();
        v_flex()
            .id("project-filter-menu")
            .test_support()
            .role(gpui_kit::Role::ListBox)
            .aria_label("Projects")
            .track_focus(&self.project_filter.focus)
            .w(px(288.))
            .gap_1()
            .capture_key_down(cx.listener(Self::filter_key))
            // The shortcut of the open chat's pin is the project's in here.
            .on_action(cx.listener(|this, _: &PinThread, window, cx| {
                let rows = this.filter_rows(cx);
                if let Some(Row::Project(id)) = rows.get(this.project_filter.highlight) {
                    this.pin_filter_row(id, window, cx);
                }
            }))
            // Inside the menu's own 4 px.
            .child(menu_search(&self.project_filter.search, cx).px_2().pt_1p5())
            .child(
                v_flex()
                    .id("project-filter-rows")
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .track_scroll(&self.project_filter.scroll)
                    .children(rows)
                    .when(empty, |list| {
                        list.child(
                            div()
                                .py_4()
                                .text_center()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child("No matching projects."),
                        )
                    }),
            )
            .into_any_element()
    }

    /// The button in the sidebar's header, with its menu.
    pub(super) fn render_project_filter(&self, cx: &mut Context<Self>) -> AnyElement {
        let scoped = self.scoped_projects();
        let label = if scoped.is_empty() {
            "Projects".to_owned()
        } else {
            format!("Projects: {}", names(&scoped))
        };
        let size = if scoped.len() > 1 { 14. } else { 16. };
        let tiles = scoped.iter().take(2).enumerate().map(|(ix, entry)| {
            let icon = entry.meta.icon.as_ref();
            div()
                .when(ix > 0, |tile| {
                    // Cuts the first one where this one lies over it.
                    tile.ml(px(-6.))
                        .border_2()
                        .border_color(cx.theme().sidebar)
                        .bg(cx.theme().sidebar)
                        .rounded(px(size / 4. + 2.))
                })
                .child(identity::project_tile(&entry.project.name, icon, size, cx))
        });
        let trigger = if scoped.is_empty() {
            icon_button("project-scope", IconName::ListFilter)
        } else {
            Button::new("project-scope")
                .ghost()
                .small()
                .size(px(28.))
                .p_0()
                .child(h_flex().children(tiles))
        };
        let shown = self.project_filter.open;
        Popover::new("project-filter")
            .anchor(gpui_kit::Anchor::TopLeft)
            .open(shown)
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                if *open != this.project_filter.open {
                    this.toggle_project_filter(window, cx);
                }
            }))
            .track_focus(&self.project_filter.focus)
            .trigger(trigger.accessibility_label(label.clone()).tooltip(label))
            .p_1()
            .when(shown, |popover| popover.child(self.render_filter_menu(cx)))
            .into_any_element()
    }

    /// The names the list is filtered to, and the way back to all of them.
    pub(super) fn render_scope_chip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let scoped = self.scoped_projects();
        if scoped.is_empty() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let icon = move |icon| Icon::new(icon).size(px(12.)).text_color(muted);
        let names = names(&scoped);
        Some(
            h_flex()
                .flex_none()
                .px_4()
                .pb_2()
                .child(
                    chip("show-all-projects", cx)
                        .max_w_full()
                        .accessibility_label(format!("Show all projects, now {names}"))
                        .tooltip("Show all projects")
                        .on_click(
                            cx.listener(|this, _, _, cx| this.set_project_scope(Vec::new(), cx)),
                        )
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap_1p5()
                                .child(icon(IconName::ListFilter))
                                .child(div().min_w_0().truncate().child(names))
                                .child(icon(IconName::X)),
                        ),
                )
                .into_any_element(),
        )
    }

    /// What the list says when it has nothing to do. `settled` when there are
    /// chats, but none still at work.
    pub(super) fn render_blank_list(&self, settled: bool, cx: &mut Context<Self>) -> AnyElement {
        let scoped = self.scoped_projects();
        let text = match (scoped.as_slice(), settled) {
            _ if self.projects.is_empty() => "No projects yet".to_owned(),
            ([], _) => "No chats yet".into(),
            ([one], true) => format!("No active chats in {}", one.project.name),
            ([one], false) => format!("No chats in {} yet", one.project.name),
            (_, true) => "No active chats in these projects".into(),
            (_, false) => "No chats in these projects yet".into(),
        };
        let button = |id: &'static str, label: &'static str| {
            chip(id, cx)
                .text_color(cx.theme().muted_foreground)
                .label(label)
        };
        let act = if self.projects.is_empty() {
            Some(
                button("add-project", "Add project")
                    .icon(IconName::Plus)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_add_project(None, window, cx)),
                    ),
            )
        } else if scoped.is_empty() {
            None
        } else {
            Some(
                button("show-all-projects", "Show all projects")
                    .on_click(cx.listener(|this, _, _, cx| this.set_project_scope(Vec::new(), cx))),
            )
        };
        v_flex()
            .id("blank-list")
            .test_support()
            .items_center()
            .gap_2()
            .px_2()
            .py_6()
            .text_center()
            .text_xs()
            .text_color(theme::palette(cx).sidebar_muted.opacity(0.8))
            .child(text)
            .children(act)
            .into_any_element()
    }
}

fn chip(id: &'static str, cx: &App) -> Button {
    filled(Button::new(id).xsmall(), cx)
}

/// A filled button on the sidebar. It has the page's surface, solid also under
/// the pointer, and so the page's text colours: the sidebar can be dark in a
/// light theme, and the reverse. The kit's outline lets the sidebar through.
pub(super) fn filled(button: Button, cx: &App) -> Button {
    let [rest, hover, active] = fills(cx);
    button
        .custom(
            ButtonCustomVariant::new(cx)
                .color(cx.theme().input)
                .hover(hover)
                .active(active),
        )
        .bg(rest)
        .border_1()
}

/// A filled button's surface at rest, under the pointer and pressed.
fn fills(cx: &App) -> [Hsla; 3] {
    let theme = cx.theme();
    [0., 0.5, 0.7].map(|wash| theme.popover.blend(theme.input.opacity(wash)))
}

fn names(projects: &[&ProjectEntry]) -> String {
    let names: Vec<_> = projects.iter().map(|p| p.project.name.as_str()).collect();
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    /// See-through fills would put the page's text on the sidebar's colour.
    #[gpui_kit::test]
    fn filled_buttons_let_no_sidebar_through(cx: &mut TestAppContext) {
        let _window = window_with_chats(cx, &["One"]);
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|cx| {
                theme::set_mode(mode, None, cx);
                assert!(fills(cx).iter().all(|fill| fill.a >= 1.), "{mode:?}");
            });
        }
    }

    #[gpui_kit::test]
    fn the_menu_picks_one_project_or_several(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let folders = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let (home, extra) = owner.update(cx, |view, cx| {
            let home = view.projects[0].project.id.clone();
            let extra = folders.each_ref().map(|folder| {
                let id = view.engine.add_project(folder.path()).unwrap().id;
                view.engine
                    .create_thread(&id, "Elsewhere", Isolation::ProjectRoot)
                    .unwrap();
                id
            });
            view.reload_projects();
            cx.notify();
            (home, extra)
        });
        let scope = |cx: &mut TestAppContext| {
            owner.read_with(cx, |view, _| {
                let scoped = view.scoped_projects();
                let mut ids: Vec<_> = scoped.iter().map(|p| p.project.id.clone()).collect();
                ids.sort();
                ids
            })
        };
        let sorted = |ids: &[&ProjectId]| {
            let mut ids: Vec<ProjectId> = ids.iter().map(|id| (*id).clone()).collect();
            ids.sort();
            ids
        };
        let press = |cx: &mut TestAppContext, keys: &[&str]| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                if !owner.read(app).project_filter.open {
                    window.click("project-scope", app);
                    window.render_frame(app);
                }
                for key in keys {
                    window.press(key, app);
                    window.render_frame(app);
                }
            })
            .unwrap();
            cx.run_until_parked();
        };
        let row_of = |cx: &mut TestAppContext, id: &ProjectId| {
            owner.read_with(cx, |view, cx| {
                let row = Row::Project(id.clone());
                let rows = view.filter_rows(cx);
                rows.iter().position(|other| *other == row).unwrap()
            })
        };

        // "All projects" is the one lit, and up from it is "Add project".
        press(cx, &["enter"]);
        assert!(scope(cx).is_empty());
        press(cx, &[]);
        let at = row_of(cx, &extra[0]);
        press(cx, &vec!["down"; at - 1]);
        press(cx, &["shift-enter"]);
        assert_eq!(scope(cx), sorted(&[&extra[0]]));
        owner.read_with(cx, |view, _| {
            assert!(view.project_filter.open, "Shift keeps the menu open");
            assert!(!view.visible_threads().contains(&ids[0]));
        });

        // Enter on the pin of the lit row pins its project and picks nothing.
        let at = row_of(cx, &extra[0]);
        let on_pin = (0..6).any(|_| {
            press(cx, &["tab"]);
            cx.update_window(window, |_, window, _| {
                let pin = window.try_find(("project-filter-pin", at));
                pin.is_some_and(|pin| pin.focused() == Some(true))
            })
            .unwrap()
        });
        assert!(on_pin, "Tab reaches the pin");
        press(cx, &["enter"]);
        owner.read_with(cx, |view, _| {
            assert!(view.project_filter.open);
            assert!(view.filter_entry(&extra[0]).unwrap().meta.pinned);
        });
        assert_eq!(scope(cx), sorted(&[&extra[0]]));

        // A pin moves nothing while the menu is open.
        let before = owner.read_with(cx, |view, cx| view.filter_rows(cx));
        owner.update(cx, |view, cx| view.set_project_pinned(&extra[1], true, cx));
        assert_eq!(owner.read_with(cx, |view, cx| view.filter_rows(cx)), before);

        // A click takes one, a Shift+click one more.
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            owner.update(app, |view, cx| {
                view.pick_filter_row(Row::Project(extra[1].clone()), true, window, cx)
            });
        })
        .unwrap();
        assert_eq!(scope(cx), sorted(&[&extra[0], &extra[1]]));

        // A chat opened from elsewhere joins, an unsent one does not.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.close_project_filter(window, cx);
                let blank = view
                    .engine
                    .create_thread(&home, UNTITLED, Isolation::ProjectRoot)
                    .unwrap();
                view.reload_projects();
                view.open_thread(&blank.id, window, cx);
                assert_eq!(view.scoped_projects().len(), 2);
                view.open_thread(&ids[0], window, cx);
                assert_eq!(view.scoped_projects().len(), 3);
            });
        })
        .unwrap();

        // The pick outlives the window; a removed project no longer counts.
        owner.update(cx, |view, cx| {
            view.set_project_scope(vec![extra[0].clone()], cx)
        });
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            owner.update(app, |view, cx| {
                let saved = ProjectFilter::new(&view.engine, window, cx).scope;
                assert_eq!(saved, [extra[0].clone()]);
            });
            assert!(window.try_find("show-all-projects").is_some());
            window.click("show-all-projects", app);
        })
        .unwrap();
        assert!(scope(cx).is_empty());
    }

    #[gpui_kit::test]
    fn an_empty_list_says_why_and_offers_a_way_out(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let folder = tempfile::tempdir().unwrap();
        owner.update(cx, |view, cx| {
            let bare = view.engine.add_project(folder.path()).unwrap().id;
            view.reload_projects();
            view.set_project_scope(vec![bare], cx);
        });
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("blank-list").is_some());
            window.click("show-all-projects", app);
            window.render_frame(app);
            assert!(window.try_find("blank-list").is_none());
            owner.read_with(app, |view, _| assert!(view.scoped_projects().is_empty()));
        })
        .unwrap();
    }
}
