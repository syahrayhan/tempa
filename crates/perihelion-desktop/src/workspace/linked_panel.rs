//! The Linked items tab: the chat's issues and pull requests, stacks as chains. It draws
//! what the app already holds; opening it asks a host nothing.

use gpui_kit::base::TestSupportExt as _;
use perihelion_engine::{LinkedLine, LinkedSort};

use super::linked::{line_entries, reference};
use super::*;
use crate::menus;
use crate::workspace::header::icon_button;

/// The indent stops growing here, as in T3 Code.
const DEEPEST: usize = 3;

/// The glyph of a row and its name for a screen reader.
fn glyph(line: &LinkedLine) -> (IconName, &'static str) {
    if line.item.issue {
        return (IconName::CircleDot, "Issue");
    }
    match line.seen.state.as_str() {
        "MERGED" => (IconName::GitMerge, "Merged"),
        "CLOSED" => (IconName::GitPullRequestClosed, "Closed"),
        "OPEN" if line.seen.draft => (IconName::GitPullRequestDraft, "Draft"),
        "OPEN" => (IconName::GitPullRequest, "Open"),
        _ => (IconName::GitPullRequest, "Not read yet"),
    }
}

/// What is under a row's title.
fn caption(line: &LinkedLine, repository: bool, watched: bool) -> String {
    let seen = &line.seen;
    let parts = [
        line.stack.map(|size| format!("Stack of {size}")),
        (repository && !line.repository.is_empty()).then(|| line.repository.clone()),
        (!seen.head.is_empty()).then(|| format!("{} → {}", seen.head, seen.base)),
        (seen.is_open() && seen.conflicting).then(|| "Conflicts".into()),
        (seen.is_open() && seen.checks_failing).then(|| "Checks failing".into()),
        (seen.is_open() && seen.checks_passing).then(|| "Checks passing".into()),
        (seen.is_open() && seen.approved).then(|| "Approved".into()),
        (seen.is_open() && seen.changes_requested).then(|| "Changes requested".into()),
        watched.then(|| "Watching".into()),
        line.from_branch.then(|| "Found on this branch".into()),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

impl Workspace {
    pub(super) fn render_linked_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = v_flex()
            .id("linked-panel")
            .test_support()
            .size_full()
            .min_h_0();
        let Some(open) = &self.open else {
            return body.into_any_element();
        };
        let id = open.thread.id.clone();
        let sort = self.engine.linked_sort();
        let list = self.engine.linked_list(&id, sort).unwrap_or_default();
        let link = (!self.read_only(&id)).then(|| {
            let id = id.clone();
            Button::new("linked-add")
                .outline()
                .small()
                .icon(IconName::Plus)
                .label("Link pull request")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_link_dialog(id.clone(), window, cx)
                }))
        });
        let muted = cx.theme().muted_foreground;
        if list.pulls.is_empty() && list.issues.is_empty() {
            return body
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .child(Icon::new(IconName::Link).size(px(24.)).text_color(muted))
                .child(
                    div()
                        .text_sm()
                        .font_medium()
                        .child("No linked pull requests"),
                )
                .child(
                    div()
                        .max_w(px(240.))
                        .text_center()
                        .text_xs()
                        .text_color(muted)
                        .child(
                            "Pull requests the agent opens from this thread land here. Link one \
                             yourself from a URL or a number.",
                        ),
                )
                .children(link)
                .into_any_element();
        }
        let mut repositories: Vec<&str> =
            list.pulls.iter().map(|l| l.repository.as_str()).collect();
        repositories.sort_unstable();
        repositories.dedup();
        let several = repositories.len() > 1;
        let shared = (repositories.len() == 1).then(|| repositories[0].to_owned());
        let heading = |label: &'static str| {
            div()
                .px_2()
                .py_1()
                .text_xs()
                .font_medium()
                .text_color(muted)
                .child(label)
        };
        // shortcut: every row is drawn; use a uniform list when a chat links hundreds.
        let mut rows: Vec<AnyElement> = Vec::new();
        if !list.issues.is_empty() {
            rows.push(heading("Issues").into_any_element());
            for (ix, line) in list.issues.iter().enumerate() {
                rows.push(self.linked_panel_row(ix, &id, line, false, cx));
            }
        }
        if !list.pulls.is_empty() {
            let sorter = (list.chains > 1).then(|| self.linked_sorter(sort, cx));
            rows.push(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(heading("Pull requests"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .children(shared),
                    )
                    .children(sorter)
                    .into_any_element(),
            );
            for (ix, line) in list.pulls.iter().enumerate() {
                let ix = list.issues.len() + ix;
                rows.push(self.linked_panel_row(ix, &id, line, several, cx));
            }
        }
        let open_count = list.pulls.iter().filter(|line| line.seen.is_open()).count();
        let count = match list.pulls.len() {
            0 => String::new(),
            n => format!("{n} linked · {open_count} open"),
        };
        body.child(
            v_flex()
                .id("linked-panel-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_2()
                .gap_0p5()
                .children(rows),
        )
        .child(
            h_flex()
                .w_full()
                .px_2()
                .py_1p5()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(count),
                )
                .children(link),
        )
        .into_any_element()
    }

    fn linked_sorter(&self, sort: LinkedSort, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let owner = cx.entity().downgrade();
        Button::new("linked-sort")
            .ghost()
            .xsmall()
            .icon(IconName::ArrowDownUp)
            .label("Sort")
            .accessibility_label(format!("Sort pull requests, {}", sort.label()))
            .tooltip("Sort pull requests")
            .dropdown_menu(move |menu, _, _| {
                LinkedSort::ALL.into_iter().fold(menu, |menu, each| {
                    let owner = owner.clone();
                    menu.item(
                        PopupMenuItem::new(each.label())
                            .checked(each == sort)
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    if let Err(error) = this.engine.set_linked_sort(each) {
                                        this.fail("Couldn't save the sort order", error);
                                    }
                                    cx.notify();
                                });
                            }),
                    )
                })
            })
    }

    fn linked_panel_row(
        &self,
        ix: usize,
        thread_id: &ThreadId,
        line: &LinkedLine,
        repository: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let url = line.item.url.clone();
        let watched = !line.item.issue && self.engine.watching(thread_id, &url);
        let reference = reference(&line.item);
        // A title is the host's text: it is only ever drawn.
        let title = if line.item.title.is_empty() {
            reference.clone()
        } else {
            format!("{reference} {}", line.item.title)
        };
        let under = caption(line, repository, watched);
        let (icon, state) = glyph(line);
        let muted = cx.theme().muted_foreground;
        let row = v_flex()
            .id(("linked-open", ix))
            .test_support()
            .role(gpui_kit::Role::Button)
            .aria_label(format!("{state}: {title}. {under}. Open"))
            .tab_index(0)
            .flex_1()
            .min_w_0()
            .px_1p5()
            .py_1()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|row| row.bg(cx.theme().accent))
            .focus_visible(|row| row.bg(cx.theme().accent))
            .tooltip({
                let tip = SharedString::from(url.clone());
                move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                }
            })
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .child(Icon::new(icon).size(px(14.)).flex_none().text_color(muted))
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(title)),
            )
            .when(!under.is_empty(), |row| {
                row.child(
                    div()
                        .w_full()
                        .pl(px(22.))
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(under),
                )
            })
            .on_click({
                let url = url.clone();
                cx.listener(move |this, _, window, cx| this.open_link(&url, false, window, cx))
            });
        let watch = (!line.item.issue && line.seen.is_open() || watched).then(|| {
            let name = if watched {
                format!("Stop watching {reference}")
            } else {
                format!("Watch {reference}")
            };
            let (url, id) = (url.clone(), thread_id.clone());
            icon_button(
                ("linked-watch", ix),
                if watched {
                    IconName::Eye
                } else {
                    IconName::EyeOff
                },
            )
            .text_color(muted)
            .accessibility_label(name.clone())
            .tooltip(name)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_watch(&id, &url, cx)))
        });
        let owner = cx.entity().downgrade();
        let (id, issue) = (thread_id.clone(), line.item.issue);
        let entries = move || line_entries(&owner, &id, &url, issue, watched);
        let in_menu = entries.clone();
        let more = icon_button(("linked-more", ix), IconName::Ellipsis)
            .text_color(muted)
            .accessibility_label(format!("Actions for {reference}"))
            .tooltip("Actions")
            .dropdown_menu(move |menu, window, cx| menus::fill(menu, &entries(), window, cx));
        h_flex()
            .id(("linked-panel-line", ix))
            .w_full()
            .min_w_0()
            .pl(px(20. * line.depth.min(DEEPEST) as f32))
            .child(row)
            .children(watch)
            .child(more)
            .context_menu(move |menu, window, cx| menus::fill(menu, &in_menu(), window, cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn the_tab_lists_the_links(cx: &mut TestAppContext) {
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
        for args in [
            vec!["init", "-q"],
            vec!["remote", "add", "origin", "git@github.com:o/r.git"],
        ] {
            let done = std::process::Command::new("git")
                .args(args)
                .current_dir(dirs[1].path())
                .status()
                .unwrap();
            assert!(done.success());
        }
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                view.engine.link_item(&ids[0], "#7", "Fix it").unwrap();
                view.open_surface(Surface::Linked, window, cx);
            });
            window.render_frame(app);
            assert!(window.try_find("panel-tab-linked-items").is_some());
            assert!(window.try_find(("linked-open", 0_usize)).is_some());
            assert!(window.try_find(("linked-watch", 0_usize)).is_some());
            assert!(window.try_find("linked-add").is_some());
        })
        .unwrap();
    }

    #[test]
    fn a_row_says_what_was_read() {
        let mut line = LinkedLine {
            item: perihelion_engine::LinkedItem {
                url: "https://github.com/o/r/pull/2".into(),
                number: 2,
                issue: false,
                title: String::new(),
            },
            repository: "o/r".into(),
            linked_at: 1,
            from_branch: false,
            seen: Default::default(),
            depth: 0,
            stack: Some(2),
        };
        assert_eq!(glyph(&line).1, "Not read yet");
        assert_eq!(caption(&line, false, false), "Stack of 2");
        line.seen.state = "OPEN".into();
        line.seen.head = "b".into();
        line.seen.base = "a".into();
        line.seen.checks_failing = true;
        assert_eq!(
            caption(&line, true, true),
            "Stack of 2 · o/r · b → a · Checks failing · Watching"
        );
        line.seen.state = "MERGED".into();
        assert_eq!(glyph(&line).1, "Merged");
        assert_eq!(caption(&line, false, false), "Stack of 2 · b → a");
    }
}
