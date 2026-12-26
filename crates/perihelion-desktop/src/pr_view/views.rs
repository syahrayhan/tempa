//! The pull request list's filters, its saved views, and closing several at once: with Shift
//! held each row offers "Close", and a press dragged across rows closes them all, after asking.

use std::ops::RangeInclusive;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _,
};
use perihelion_engine::{PrListFilter, PrListSort, PrListState, SavedPrView};
use perihelion_git::{PrAction, PullRequestInfo, RepoId};

use super::{PrView, error_text};
use crate::motion::Button;

const STATES: [(&str, &str, PrListState); 4] = [
    ("pr-state-open", "Open", PrListState::Open),
    ("pr-state-closed", "Closed", PrListState::Closed),
    ("pr-state-merged", "Merged", PrListState::Merged),
    ("pr-state-all", "All", PrListState::All),
];

const SORTS: [(&str, PrListSort); 3] = [
    ("Newest shown", PrListSort::Newest),
    ("Oldest shown", PrListSort::Oldest),
    ("Recently updated", PrListSort::Updated),
];

/// Rows being dragged over to close them.
struct Sweep {
    /// The address of the row pressed.
    anchor: String,
    /// What closes on release, as number and address: the list may be read again meanwhile.
    rows: Vec<(u64, String)>,
    _escape: Subscription,
}

/// The name being typed for a new view, or for the one at `rename`.
struct Naming {
    /// The view's name: another window may change the list, so a place in it does not last.
    rename: Option<String>,
}

pub(super) struct Views {
    pub(super) filter: PrListFilter,
    search: Entity<InputState>,
    name: Entity<InputState>,
    saved: Vec<SavedPrView>,
    /// The saved view last picked, which "Update", "Rename" and "Delete" act on.
    selected: Option<String>,
    naming: Option<Naming>,
    /// Shift is held over the list, so rows offer "Close".
    pub(super) speed: bool,
    sweep: Option<Sweep>,
    closing: bool,
    /// Why a save or a close did not work.
    notice: Option<SharedString>,
    _search: Subscription,
}

impl Views {
    pub(super) fn new(window: &mut Window, cx: &mut Context<PrView>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search pull requests"));
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("PRs Requesting My Review"));
        let _search = cx.subscribe(&search, |this, search, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.views.filter.query = search.read(cx).value().trim().to_string();
                this.load_list(cx);
            }
        });
        Self {
            filter: PrListFilter::default(),
            search,
            name,
            saved: Vec::new(),
            selected: None,
            naming: None,
            speed: false,
            sweep: None,
            closing: false,
            notice: None,
            _search,
        }
    }

    /// Whether the row of the pull request at `url` is under the drag.
    pub(super) fn swept(&self, url: &str) -> bool {
        self.sweep
            .as_ref()
            .is_some_and(|sweep| sweep.rows.iter().any(|row| row.1 == url))
    }
}

/// Why `name` cannot name a view, where `rename` is the view that may keep its own.
fn name_error(name: &str, saved: &[SavedPrView], rename: Option<&str>) -> Option<&'static str> {
    if name.is_empty() {
        return Some("Name the view.");
    }
    let taken = saved
        .iter()
        .any(|view| Some(view.name.as_str()) != rename && view.name.eq_ignore_ascii_case(name));
    taken.then_some("Another view has this name.")
}

/// The list the filter asks for, in its order.
pub(super) fn read_list(
    dir: &std::path::Path,
    filter: &PrListFilter,
    limit: usize,
) -> Result<Vec<PullRequestInfo>, String> {
    let updated = filter.sort == PrListSort::Updated;
    let plain = filter.state == PrListState::Open && filter.query.is_empty() && !updated;
    let mut prs = if plain {
        perihelion_git::list_open_prs(dir, limit).map_err(error_text)?
    } else {
        let repo = perihelion_git::page_repo(dir)
            .map_err(error_text)?
            .ok_or("Filters need an `origin` remote on GitHub or GitLab.")?;
        let state = filter.state.as_str();
        perihelion_git::search_prs(dir, &repo, state, &filter.query, limit, updated)
            .map_err(error_text)?
    };
    match filter.sort {
        PrListSort::Newest => prs.sort_by_key(|pr| std::cmp::Reverse(pr.number)),
        PrListSort::Oldest => prs.sort_by_key(|pr| pr.number),
        PrListSort::Updated => {}
    }
    Ok(prs)
}

impl PrView {
    /// Reads the saved views again; another chat's view may have changed them.
    pub(super) fn load_views(&mut self) {
        if let Ok(settings) = self.engine.settings() {
            self.views.saved = settings.pull_request_views;
        }
        let views = &mut self.views;
        if views
            .selected
            .as_ref()
            .is_some_and(|name| !views.saved.iter().any(|view| view.name == *name))
        {
            views.selected = None;
        }
    }

    fn save_views(&mut self, edit: impl FnOnce(&mut Vec<SavedPrView>), cx: &mut Context<Self>) {
        let saved = self
            .engine
            .update_settings(|settings| edit(&mut settings.pull_request_views));
        match saved {
            Ok(settings) => {
                self.views.saved = settings.pull_request_views;
                self.views.notice = None;
            }
            Err(error) => {
                self.views.notice = Some(format!("Couldn't save the view: {error}").into());
            }
        }
        cx.notify();
    }

    fn set_filter(&mut self, filter: PrListFilter, window: &mut Window, cx: &mut Context<Self>) {
        let query = filter.query.clone();
        self.views
            .search
            .update(cx, |input, cx| input.set_value(query, window, cx));
        self.views.filter = filter;
        self.load_list(cx);
    }

    fn apply_view(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.views.saved.iter().find(|view| view.name == name) else {
            return;
        };
        let filter = view.filter.clone();
        self.views.selected = Some(view.name.clone());
        self.set_filter(filter, window, cx);
    }

    fn name_view(&mut self, rename: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let name = rename.clone().unwrap_or_default();
        self.views.name.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        self.views.naming = Some(Naming { rename });
        cx.notify();
    }

    fn save_name(&mut self, cx: &mut Context<Self>) {
        let Some(Naming { rename }) = &self.views.naming else {
            return;
        };
        let rename = rename.clone();
        let name = self.views.name.read(cx).value().trim().to_string();
        if let Some(error) = name_error(&name, &self.views.saved, rename.as_deref()) {
            self.views.notice = Some(error.into());
            cx.notify();
            return;
        }
        let filter = self.views.filter.clone();
        let new = name.clone();
        self.save_views(
            |saved| match saved
                .iter_mut()
                .find(|view| Some(&view.name) == rename.as_ref())
            {
                Some(view) => view.name = new,
                // Removed meanwhile, it is saved again.
                None => saved.push(SavedPrView { name: new, filter }),
            },
            cx,
        );
        if self.views.notice.is_none() {
            self.views.selected = Some(name);
            self.views.naming = None;
        }
    }

    pub(super) fn pr_filters(&self, cx: &mut Context<Self>) -> AnyElement {
        let views = &self.views;
        let selected = views
            .selected
            .as_ref()
            .and_then(|name| views.saved.iter().find(|view| view.name == *name));
        let modified = selected.is_some_and(|view| view.filter != views.filter);
        let label = match selected {
            Some(view) if modified => format!("{} *", view.name),
            Some(view) => view.name.clone(),
            None => "Views".to_string(),
        };
        let selected = selected.map(|view| view.name.clone());
        let sort = views.filter.sort;
        let sort_label = SORTS
            .iter()
            .find(|(_, value)| *value == sort)
            .map_or(SORTS[0].0, |(label, _)| label);
        let names: Vec<String> = views.saved.iter().map(|view| view.name.clone()).collect();
        let owner = cx.entity().downgrade();
        let sort_menu = owner.clone();
        v_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_1p5()
            .child(Input::new(&views.search).id("pr-search"))
            .child(h_flex().gap_1().children(STATES.map(|(id, label, state)| {
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .label(label)
                    .accessibility_label(format!("{label} pull requests"))
                    .selected(views.filter.state == state)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.views.filter.state = state;
                        this.load_list(cx);
                    }))
            })))
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("pr-sort")
                            .outline()
                            .xsmall()
                            .label(sort_label)
                            .accessibility_label("Sort pull requests")
                            .dropdown_menu(move |menu, _, _| {
                                SORTS.iter().fold(menu, |menu, &(label, value)| {
                                    let owner = sort_menu.clone();
                                    menu.item(
                                        PopupMenuItem::new(label).checked(value == sort).on_click(
                                            move |_, _, cx| {
                                                let _ = owner.update(cx, |this, cx| {
                                                    this.views.filter.sort = value;
                                                    this.load_list(cx);
                                                });
                                            },
                                        ),
                                    )
                                })
                            }),
                    )
                    .child(
                        Button::new("pr-views")
                            .outline()
                            .xsmall()
                            .label(label)
                            .accessibility_label("Saved pull request views")
                            .dropdown_menu(move |menu, _, _| {
                                let menu = names.iter().fold(menu, |menu, name| {
                                    let owner = owner.clone();
                                    let checked = selected.as_ref() == Some(name) && !modified;
                                    let named = name.clone();
                                    menu.item(
                                        PopupMenuItem::new(name.clone()).checked(checked).on_click(
                                            move |_, window, cx| {
                                                let _ = owner.update(cx, |this, cx| {
                                                    this.apply_view(&named, window, cx)
                                                });
                                            },
                                        ),
                                    )
                                });
                                let save = owner.clone();
                                let menu = menu.when(!names.is_empty(), |menu| menu.separator());
                                let menu = menu.item(
                                    PopupMenuItem::new("Save current view\u{2026}").on_click(
                                        move |_, window, cx| {
                                            let _ = save.update(cx, |this, cx| {
                                                this.name_view(None, window, cx)
                                            });
                                        },
                                    ),
                                );
                                let Some(name) = selected.clone() else {
                                    return menu;
                                };
                                let (update, rename, delete) =
                                    (owner.clone(), owner.clone(), owner.clone());
                                let (updated, renamed) = (name.clone(), name.clone());
                                menu.when(modified, |menu| {
                                    menu.item(PopupMenuItem::new("Update saved view").on_click(
                                        move |_, _, cx| {
                                            let _ = update.update(cx, |this, cx| {
                                                let filter = this.views.filter.clone();
                                                this.save_views(
                                                    |saved| {
                                                        if let Some(view) = saved
                                                            .iter_mut()
                                                            .find(|view| view.name == updated)
                                                        {
                                                            view.filter = filter;
                                                        }
                                                    },
                                                    cx,
                                                );
                                            });
                                        },
                                    ))
                                })
                                .item(PopupMenuItem::new("Rename view\u{2026}").on_click(
                                    move |_, window, cx| {
                                        let _ = rename.update(cx, |this, cx| {
                                            this.name_view(Some(renamed.clone()), window, cx)
                                        });
                                    },
                                ))
                                .item(
                                    PopupMenuItem::new("Delete view").on_click(move |_, _, cx| {
                                        let _ = delete.update(cx, |this, cx| {
                                            this.views.selected = None;
                                            this.save_views(
                                                |saved| saved.retain(|view| view.name != name),
                                                cx,
                                            );
                                        });
                                    }),
                                )
                            }),
                    ),
            )
            .when(views.naming.is_some(), |this| {
                this.child(
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&views.name).id("pr-view-name")),
                        )
                        .child(
                            Button::new("pr-view-save")
                                .primary()
                                .xsmall()
                                .label("Save")
                                .on_click(cx.listener(|this, _, _, cx| this.save_name(cx))),
                        )
                        .child(
                            Button::new("pr-view-cancel")
                                .ghost()
                                .xsmall()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.views.naming = None;
                                    this.views.notice = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .children(
                views
                    .notice
                    .clone()
                    .map(|notice| div().text_xs().text_color(cx.theme().danger).child(notice)),
            )
            .into_any_element()
    }

    /// The row's "Close", shown while Shift is held or the row is under the drag.
    pub(super) fn close_button(
        &self,
        ix: usize,
        number: u64,
        url: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pressed = (number, url.clone());
        div()
            .flex_none()
            .pr_2()
            .on_mouse_down(
                gpui_kit::MouseButton::Left,
                cx.listener(move |this, _, _, cx| this.start_sweep(pressed.clone(), cx)),
            )
            .child(
                Button::new(("pr-close", ix))
                    .outline()
                    .danger()
                    .xsmall()
                    .label("Close")
                    .accessibility_label(format!("Close #{number}"))
                    .tooltip("Close, or drag across rows to close several")
                    .disabled(self.views.closing)
                    // A pointer press is the drag's; this is the keyboard.
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if matches!(event, ClickEvent::Keyboard(_)) {
                            this.ask_to_close(vec![(number, url.clone())], window, cx);
                        }
                    })),
            )
            .into_any_element()
    }

    fn start_sweep(&mut self, pressed: (u64, String), cx: &mut Context<Self>) {
        if self.views.closing {
            return;
        }
        let owner = cx.entity().downgrade();
        let escape = cx.intercept_keystrokes(move |event, _, cx| {
            if event.keystroke.key == "escape" {
                let _ = owner.update(cx, |this, cx| {
                    this.views.sweep = None;
                    cx.notify();
                });
                cx.stop_propagation();
            }
        });
        self.views.sweep = Some(Sweep {
            anchor: pressed.1.clone(),
            rows: vec![pressed],
            _escape: escape,
        });
        cx.notify();
    }

    /// The pointer is on the row at `ix` of the list as it is drawn now.
    pub(super) fn drag_sweep(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(sweep) = self.views.sweep.as_ref() else {
            return;
        };
        let anchor = self.prs.iter().position(|pr| pr.url == sweep.anchor);
        let Some(anchor) = anchor else { return };
        let rows = self.open_rows(anchor.min(ix)..=anchor.max(ix));
        if let Some(sweep) = self.views.sweep.as_mut()
            && sweep.rows != rows
        {
            sweep.rows = rows;
            cx.notify();
        }
    }

    pub(super) fn finish_sweep(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sweep) = self.views.sweep.take() {
            self.ask_to_close(sweep.rows, window, cx);
            cx.notify();
        }
    }

    /// The open pull requests of `rows`, each named by its own address.
    fn open_rows(&self, rows: RangeInclusive<usize>) -> Vec<(u64, String)> {
        self.prs
            .iter()
            .enumerate()
            .filter(|(ix, pr)| rows.contains(ix) && pr.state == "OPEN")
            .map(|(_, pr)| (pr.number, pr.url.clone()))
            .collect()
    }

    /// Asks once, naming the numbers, before anything is closed.
    fn ask_to_close(
        &mut self,
        targets: Vec<(u64, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() || self.views.closing {
            return;
        }
        let owner = cx.entity().downgrade();
        let numbers: Vec<String> = targets.iter().map(|(n, _)| format!("#{n}")).collect();
        let title = if targets.len() == 1 {
            "Close this pull request?"
        } else {
            "Close these pull requests?"
        };
        let description = format!("{} will be closed without merging.", numbers.join(", "));
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (owner, targets) = (owner.clone(), targets.clone());
            alert
                .title(title)
                .description(description.clone())
                .confirm()
                .ok_text("Close")
                .on_ok(move |_, _, cx| {
                    let _ = owner.update(cx, |this, cx| this.close_prs(targets.clone(), cx));
                    true
                })
        });
    }

    fn close_prs(&mut self, targets: Vec<(u64, String)>, cx: &mut Context<Self>) {
        if self.views.closing {
            return;
        }
        self.views.closing = true;
        self.views.notice = None;
        let dir = self.worktree.clone();
        cx.spawn(async move |this, cx| {
            let failed = cx
                .background_spawn(async move {
                    let mut failed = Vec::new();
                    for (number, url) in targets {
                        let closed = RepoId::from_pr_url(&url)
                            .ok_or_else(|| "its address is not one Perihelion reads".to_string())
                            .and_then(|repo| {
                                perihelion_git::run_pr_change(&dir, &repo, number, &PrAction::Close)
                                    .map_err(error_text)
                            });
                        if let Err(error) = closed {
                            failed.push(format!("Couldn't close #{number}: {error}"));
                        }
                    }
                    failed
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.views.closing = false;
                this.views.notice = (!failed.is_empty()).then(|| failed.join("\n").into());
                this.refresh_all(cx);
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{info, open};
    use super::*;
    use gpui_kit::TestAppContext;
    use gpui_kit::component::WindowExt as _;

    #[test]
    fn a_view_needs_a_name_of_its_own() {
        let saved = vec![SavedPrView {
            name: "Mine".into(),
            ..SavedPrView::default()
        }];
        assert_eq!(name_error("", &saved, None), Some("Name the view."));
        assert!(name_error("mine", &saved, None).is_some());
        assert_eq!(name_error("Mine", &saved, Some("Mine")), None);
        assert_eq!(name_error("Theirs", &saved, None), None);
    }

    #[gpui_kit::test]
    fn a_view_brings_its_filter_back(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.views.filter.query = "sync".into();
                view.name_view(None, window, cx);
                view.views
                    .name
                    .update(cx, |input, cx| input.set_value("Mine", window, cx));
                view.save_name(cx);
                assert_eq!(view.views.selected.as_deref(), Some("Mine"));
                view.set_filter(PrListFilter::default(), window, cx);
                view.apply_view("Mine", window, cx);
                assert_eq!(view.views.filter.query, "sync");
                assert_eq!(view.engine.settings().unwrap().pull_request_views.len(), 1);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_drag_takes_the_open_rows_and_escape_drops_it(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.run_until_parked();
        view.update(cx, |view, cx| {
            let mut merged = info(2, "b");
            merged.state = "MERGED".into();
            view.prs = vec![info(1, "a"), merged, info(3, "c")];
            view.start_sweep((3, info(3, "c").url), cx);
            view.drag_sweep(0, cx);
            assert!(view.views.swept(&info(1, "a").url));
            assert!(!view.views.swept(&info(2, "b").url));
            let numbers: Vec<u64> = view.open_rows(0..=2).iter().map(|row| row.0).collect();
            assert_eq!(numbers, [1, 3]);
        });
        cx.update_window(window.into(), |_, window, app| {
            let escape = gpui_kit::Keystroke::parse("escape").unwrap();
            window.dispatch_keystroke(escape, app);
        })
        .unwrap();
        view.update(cx, |view, _| {
            assert!(!view.views.swept(&info(1, "a").url));
        });
    }

    #[gpui_kit::test]
    fn a_reload_during_a_press_changes_nothing_that_was_pressed(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.prs = vec![info(1, "a"), info(3, "c")];
                view.start_sweep((3, info(3, "c").url), cx);
                view.prs = vec![info(9, "d"), info(1, "a"), info(3, "c")];
                let pressed = view.views.sweep.as_ref().unwrap().rows.clone();
                assert_eq!(pressed, [(3, info(3, "c").url)]);
                view.finish_sweep(window, cx);
                // Asked first; nothing is closed yet.
                assert!(!view.views.closing);
            });
            assert!(window.has_active_dialog(app));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_saved_view_is_changed_by_its_name_not_its_place(cx: &mut TestAppContext) {
        let (view, window, _data) = open(cx);
        cx.update_window(window.into(), |_, window, app| {
            view.update(app, |view, cx| {
                let named = |name: &str| SavedPrView {
                    name: name.into(),
                    ..SavedPrView::default()
                };
                view.save_views(|saved| saved.extend(["a", "b", "c"].map(named)), cx);
                view.name_view(Some("b".into()), window, cx);
                view.views
                    .name
                    .update(cx, |input, cx| input.set_value("mine", window, cx));
                // Another window removes the first one meanwhile.
                view.engine
                    .update_settings(|settings| {
                        settings.pull_request_views.remove(0);
                    })
                    .unwrap();
                view.save_name(cx);
                let names: Vec<String> = view
                    .engine
                    .settings()
                    .unwrap()
                    .pull_request_views
                    .into_iter()
                    .map(|view| view.name)
                    .collect();
                assert_eq!(names, ["mine", "c"]);
            });
        })
        .unwrap();
    }
}
