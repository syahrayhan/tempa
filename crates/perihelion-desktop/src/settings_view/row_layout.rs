//! Settings → General → Sidebar thread rows: a dialog that arranges what a
//! chat's row shows, over sample rows drawn as the sidebar draws them.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
    button::ButtonVariants as _,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    radio::Radio,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, Context, DragMoveEvent, Entity, FocusHandle,
    InteractiveElement as _, IntoElement as _, KeyDownEvent, ParentElement as _, Pixels, Point,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window,
    base::TestSupportExt as _, canvas, div, prelude::FluentBuilder as _, px, relative,
};
use perihelion_engine::{RowItem, RowLayout, RowLine, RowPlace, RowToken};

use super::{Look, SettingsView, setting_row};
use crate::motion::Button;
use crate::theme;
use crate::workspace::thread_row::{ChatRow, RowKind, RowStatus};

/// How wide the sample rows are: the sidebar's own first width.
const PREVIEW_WIDTH: Pixels = px(256.);

/// Where the lanes and their items are on screen, as last drawn.
#[derive(Default)]
struct Geometry {
    lanes: Vec<(RowLine, Bounds<Pixels>)>,
    items: Vec<(RowPlace, Bounds<Pixels>)>,
}

impl Geometry {
    /// The place under the pointer, counted without the item being dragged.
    /// Nothing moves while dragging, so the places stay put.
    fn target(&self, from: RowPlace, item: RowItem, at: Point<Pixels>) -> Option<RowPlace> {
        let (line, _) = self
            .lanes
            .iter()
            .find(|(_, lane)| at.y >= lane.top() - px(4.) && at.y <= lane.bottom() + px(4.))?;
        if *line == RowLine::Hidden && item == RowItem::Title {
            return None;
        }
        let before = |place: &RowPlace, chip: &Bounds<Pixels>| {
            place.0 == *line
                && *place != from
                && (chip.bottom() < at.y || (chip.top() <= at.y && chip.center().x < at.x))
        };
        let index = self.items.iter().filter(|(p, b)| before(p, b)).count();
        Some((*line, index))
    }
}

/// An item under the pointer, drawn as its chip.
#[derive(Clone)]
struct DraggedItem {
    from: RowPlace,
    token: RowToken,
}

impl Render for DraggedItem {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui_kit::IntoElement {
        chip_frame(cx).shadow_md().child(face(self.token, cx))
    }
}

struct RowLayoutEditor {
    owner: WeakEntity<SettingsView>,
    layout: RowLayout,
    /// `None` shows one sample of every status.
    seed: Option<u64>,
    selected: Option<usize>,
    /// The focus of each place, so it can follow an item the arrows moved.
    places: HashMap<RowPlace, FocusHandle>,
    geometry: Rc<RefCell<Geometry>>,
    /// The item being dragged, and where it would land.
    dragging: Option<(RowPlace, Option<RowPlace>)>,
}

impl RowLayoutEditor {
    fn save(&mut self, cx: &mut Context<Self>) {
        let stored = self.layout.stored();
        // Read back what the sidebar will read.
        self.layout = RowLayout::resolve(&stored);
        let _ = self.owner.update(cx, |settings, cx| {
            settings.set(cx, |s| s.sidebar_row_layout = stored);
            cx.notify();
        });
        cx.notify();
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.layout = RowLayout::default();
        self.save(cx);
    }

    fn drop_item(&mut self, dragged: &DraggedItem, cx: &mut Context<Self>) {
        if let Some((_, Some(target))) = self.dragging.take() {
            self.layout.move_item(dragged.from, target);
            self.save(cx);
        }
    }

    fn move_with_key(
        &mut self,
        (line, at): RowPlace,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let row = line as usize;
        let to = match event.keystroke.key.as_str() {
            "left" => at.checked_sub(1).map(|at| (line, at)),
            "right" => (at + 1 < self.layout.line(line).len()).then_some((line, at + 1)),
            "up" => row.checked_sub(1).map(|row| (RowLine::ALL[row], at)),
            "down" => RowLine::ALL.get(row + 1).map(|line| (*line, at)),
            _ => return,
        };
        cx.stop_propagation();
        let Some(to) = to else { return };
        let moved = self.layout.move_item((line, at), to);
        self.save(cx);
        // A hidden spacer is gone, so the focus goes to what took its place.
        let left = self.layout.line(line).len();
        let focus = moved.or_else(|| left.checked_sub(1).map(|last| (line, at.min(last))));
        if let Some(focus) = focus {
            self.place_focus(focus, cx).focus(window, cx);
        }
    }

    fn place_focus(&mut self, place: RowPlace, cx: &mut Context<Self>) -> FocusHandle {
        self.places
            .entry(place)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    fn render_preview(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let rows = samples(self.seed, cx).into_iter().enumerate();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Preview")
                    .child(
                        Button::new("row-layout-randomize")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Shuffle)
                            .label("Randomize")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.seed = Some(this.seed.unwrap_or_default() + 1);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .id("row-layout-preview")
                    .max_h(px(384.))
                    .items_start()
                    .justify_center()
                    .overflow_y_scroll()
                    .rounded(crate::theme::layout::radius_lg())
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.6))
                    .px_4()
                    .py_3()
                    .child(
                        v_flex()
                            .w(PREVIEW_WIDTH)
                            .p_1()
                            .rounded(theme.radius)
                            .bg(theme.sidebar)
                            .text_color(theme.sidebar_foreground)
                            .children(rows.map(|(ix, mut row)| {
                                row.selected = self.selected == Some(ix);
                                row.recedes &= !row.selected;
                                let id = SharedString::from(format!("sample-{ix}"));
                                let body = row.render(&id, RowKind::Card, &self.layout, None, cx);
                                div()
                                    .id(id)
                                    .py_2()
                                    .px_2p5()
                                    .rounded(cx.theme().radius)
                                    .when(row.selected, |this| {
                                        this.bg(theme::palette(cx).row_active)
                                    })
                                    .hover(|style| style.bg(theme::palette(cx).row_hover))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let same = this.selected == Some(ix);
                                        this.selected = (!same).then_some(ix);
                                        cx.notify();
                                    }))
                                    .child(body)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_lane(&mut self, line: RowLine, cx: &mut Context<Self>) -> AnyElement {
        let hidden = line == RowLine::Hidden;
        let tokens = self.layout.line(line).to_vec();
        // A drag that ended elsewhere leaves its last place behind.
        let dragging = self.dragging.filter(|_| cx.has_active_drag());
        let insert_at = dragging
            .and_then(|(_, target)| target)
            .filter(|(target, _)| *target == line)
            .map(|(_, at)| at);
        let theme = cx.theme();
        let (radius, border, muted, ring, quiet) = (
            crate::theme::layout::radius_lg(),
            theme.border,
            theme.muted,
            theme.ring,
            theme.muted_foreground,
        );
        let primary = theme.primary;
        let marker = || {
            div()
                .flex_none()
                // Cancels the lane's gap, so the mark pushes nothing aside.
                .mx(px(-4.))
                .w(px(2.))
                .h(px(20.))
                .rounded_full()
                .bg(primary)
                .into_any_element()
        };
        let geometry = self.geometry.clone();
        let mut chips = Vec::new();
        let mut position = 0;
        for (at, token) in tokens.iter().enumerate() {
            let dragged = dragging.is_some_and(|(from, _)| from == (line, at));
            if insert_at == Some(position) && !dragged {
                chips.push(marker());
            }
            position += usize::from(!dragged);
            chips.push(self.render_chip((line, at), *token, dragged, cx));
        }
        if insert_at.is_some_and(|at| at >= position) {
            chips.push(marker());
        }
        let empty = hidden && chips.is_empty();
        h_flex()
            .relative()
            .min_h(px(44.))
            .gap_3()
            .items_center()
            .px_3()
            .py(px(6.))
            .rounded(radius)
            .border_1()
            .border_color(match (insert_at, hidden) {
                (Some(_), _) => ring.opacity(0.5),
                (None, true) => border,
                (None, false) => gpui_kit::transparent_black(),
            })
            .when(hidden, |this| this.border_dashed())
            .when(!hidden, |this| this.bg(muted.opacity(0.5)))
            .child(
                canvas(
                    move |bounds, _, _| geometry.borrow_mut().lanes.push((line, bounds)),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(56.))
                    .text_xs()
                    .text_color(quiet)
                    .child(line.label()),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(chips)
                    .when(empty, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(quiet.opacity(0.7))
                                .child("Drop an item here to hide it."),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_chip(
        &mut self,
        place: RowPlace,
        token: RowToken,
        dragged: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (line, at) = place;
        let name = token.item.label();
        let id = SharedString::from(format!("row-item-{}-{at}", line.id()));
        let focus = self.place_focus(place, cx).tab_stop(true).tab_index(0);
        let ring = cx.theme().ring;
        let geometry = self.geometry.clone();
        let of = self.layout.line(line).len();
        let spacer = token.item == RowItem::Spacer;
        chip_frame(cx)
            .relative()
            .when(spacer, |this| {
                this.flex_1()
                    .min_w(px(64.))
                    .justify_center()
                    .border_dashed()
                    .bg(gpui_kit::transparent_black())
            })
            .when(dragged, |this| this.opacity(0.4))
            .child(
                canvas(
                    move |bounds, _, _| geometry.borrow_mut().items.push((place, bounds)),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                h_flex()
                    .id(id)
                    .test_support()
                    .track_focus(&focus)
                    .focus_visible(move |style| style.border_color(ring))
                    .border_1()
                    .border_color(gpui_kit::transparent_black())
                    .h_full()
                    .min_w_0()
                    .px_1()
                    .when(spacer, |this| this.w_full().justify_center())
                    .rounded(cx.theme().radius)
                    .cursor_grab()
                    .aria_label(format!("Move {name}, {}, {} of {of}", line.label(), at + 1))
                    .tooltip(move |window, cx| Tooltip::new(name).build(window, cx))
                    .on_key_down(cx.listener(move |this, event, window, cx| {
                        this.move_with_key(place, event, window, cx)
                    }))
                    .on_drag(DraggedItem { from: place, token }, |dragged, _, _, cx| {
                        cx.new(|_| dragged.clone())
                    })
                    .child(face(token, cx)),
            )
            .when(!token.item.forms().is_empty(), |this| {
                let owner = cx.entity().downgrade();
                this.child(
                    Button::new(SharedString::from(format!("row-form-{}", token.item.id())))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronDown)
                        .accessibility_label(format!("Show {name} as"))
                        .dropdown_menu(move |menu, _, _| {
                            token.item.forms().iter().fold(menu, |menu, form| {
                                let (owner, form) = (owner.clone(), *form);
                                menu.item(
                                    PopupMenuItem::new(form.label())
                                        .checked(token.form == Some(form))
                                        .on_click(move |_, _, cx| {
                                            let _ = owner.update(cx, |this, cx| {
                                                this.layout.set_form(place, form);
                                                this.save(cx);
                                            });
                                        }),
                                )
                            })
                        }),
                )
            })
            .into_any_element()
    }

    fn render_height_choice(&self, cx: &mut Context<Self>) -> AnyElement {
        let choice = |same: bool, label: &'static str, cx: &mut Context<Self>| {
            let theme = cx.theme();
            let picked = self.layout.same_height == same;
            h_flex()
                .id(label)
                .flex_1()
                .gap_3()
                .p_2p5()
                .items_center()
                .cursor_pointer()
                .rounded(crate::theme::layout::radius_lg())
                .border_1()
                .border_color(if picked {
                    theme.ring.opacity(0.6)
                } else {
                    theme.border
                })
                .when(picked, |this| this.bg(theme.accent.opacity(0.4)))
                .child(height_sketch(same, cx))
                .child(
                    Radio::new(SharedString::from(format!("{label} radio")))
                        .checked(picked)
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.layout.same_height = same;
                            this.save(cx);
                        })),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.layout.same_height = same;
                    this.save(cx);
                }))
        };
        v_flex()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Row height"),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(choice(false, "Fit each thread", cx))
                    .child(choice(true, "Same height", cx)),
            )
            .into_any_element()
    }
}

impl Render for RowLayoutEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui_kit::IntoElement {
        *self.geometry.borrow_mut() = Geometry::default();
        let lanes = RowLine::ALL.map(|line| self.render_lane(line, cx));
        let quiet = cx.theme().muted_foreground;
        v_flex()
            .id("row-layout-editor")
            .gap_5()
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DraggedItem>, _, cx| {
                    let dragged = event.drag(cx).clone();
                    let target = this.geometry.borrow().target(
                        dragged.from,
                        dragged.token.item,
                        event.event.position,
                    );
                    let dragging = Some((dragged.from, target));
                    if this.dragging != dragging {
                        this.dragging = dragging;
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(|this, dragged: &DraggedItem, _, cx| this.drop_item(dragged, cx)))
            .child(self.render_preview(cx))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .justify_between()
                            .text_xs()
                            .text_color(quiet)
                            .child("Layout · drag items to move them")
                            .child(
                                Button::new("row-layout-spacer")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Plus)
                                    .label("Spacer")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.layout.add_spacer();
                                        this.save(cx);
                                    })),
                            ),
                    )
                    .child(v_flex().gap(px(6.)).children(lanes)),
            )
            .child(div().mt(px(-12.)).text_xs().text_color(quiet).child(
                "A thread's status, such as Working or Done, shows in place of its time. \
                 With the time hidden, the status stays at the end of the top line.",
            ))
            .child(self.render_height_choice(cx))
    }
}

impl SettingsView {
    pub(super) fn render_row_layout(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let is_default = RowLayout::resolve(&self.settings.sidebar_row_layout).is_default();
        let control = h_flex()
            .gap_2()
            .when(!is_default, |row| {
                row.child(
                    Button::new("row-layout-reset")
                        .ghost()
                        .xsmall()
                        .label("Reset")
                        .accessibility_label("Reset sidebar thread rows to default")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set(cx, |s| s.sidebar_row_layout.clear());
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("row-layout")
                    .outline()
                    .small()
                    .label("Customize")
                    .on_click(cx.listener(|this, _, window, cx| this.open_row_layout(window, cx))),
            );
        setting_row(
            look,
            "Sidebar thread rows",
            Some("Choose what sidebar thread cards show, and where.".into()),
            control,
        )
    }

    fn open_row_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let layout = RowLayout::resolve(&self.settings.sidebar_row_layout);
        let editor = cx.new(|_| RowLayoutEditor {
            owner,
            layout,
            seed: None,
            selected: None,
            places: HashMap::new(),
            geometry: Rc::default(),
            dragging: None,
        });
        window.open_dialog(cx, move |dialog, window, cx| {
            let room = window.viewport_size() - gpui_kit::size(px(48.), px(48.));
            dialog
                .title("Sidebar thread rows")
                .w(px(768.).min(room.width))
                .child(
                    v_flex()
                        .gap_4()
                        .child(
                            v_flex()
                                .id("row-layout-dialog")
                                .gap_4()
                                .max_h(px(800.).min(room.height - px(144.)))
                                .overflow_y_scroll()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("Choose what each thread row shows, and where."),
                                )
                                .child(editor.clone()),
                        )
                        .child(dialog_footer(&editor, cx)),
                )
        });
    }
}

fn dialog_footer(editor: &Entity<RowLayoutEditor>, cx: &App) -> impl gpui_kit::IntoElement {
    let is_default = editor.read(cx).layout.is_default();
    let editor = editor.clone();
    h_flex()
        .justify_end()
        .gap_2()
        .child(
            Button::new("row-layout-dialog-reset")
                .ghost()
                .label("Reset")
                .disabled(is_default)
                .on_click(move |_, _, cx| editor.update(cx, |this, cx| this.reset(cx))),
        )
        .child(
            Button::new("row-layout-done")
                .primary()
                .label("Done")
                .on_click(|_, window, cx| window.close_dialog(cx)),
        )
}

fn chip_frame(cx: &App) -> gpui_kit::Div {
    let theme = cx.theme();
    h_flex()
        .h(px(28.))
        .max_w(px(280.))
        .items_center()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .text_color(theme.foreground)
        .text_xs()
}

/// A chip names its item; the sample rows show how the sidebar draws it.
fn face(token: RowToken, cx: &App) -> AnyElement {
    let quiet = cx.theme().muted_foreground;
    let icon = match token.item {
        RowItem::Title => IconName::Type,
        RowItem::ProjectIcon => IconName::SquareDashed,
        RowItem::ProjectName => IconName::Folder,
        RowItem::Branch => IconName::GitBranch,
        RowItem::Terminals => IconName::Terminal,
        RowItem::Subagents => IconName::Bot,
        RowItem::Provider => IconName::Cpu,
        RowItem::Time => IconName::Clock,
        RowItem::Spacer => {
            return div().text_color(quiet).child("space").into_any_element();
        }
    };
    h_flex()
        .min_w_0()
        .gap(px(6.))
        .items_center()
        .child(
            Icon::new(IconName::GripVertical)
                .size(px(12.))
                .text_color(quiet.opacity(0.5)),
        )
        .child(Icon::new(icon).size(px(14.)).text_color(quiet))
        .child(div().min_w_0().truncate().child(token.item.label()))
        .children(token.form.map(|form| {
            div()
                .flex_none()
                .text_color(quiet.opacity(0.7))
                .child(form.label())
        }))
        .into_any_element()
}

/// Three small rows: one full, one with only a title, one without a last line.
fn height_sketch(same: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let row = |lines: [bool; 3]| {
        let widths = [0.6, 1., 0.8];
        v_flex()
            .gap_1()
            .px_2()
            .py(px(6.))
            .rounded(px(2.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .children((0..3).filter(|line| lines[*line] || same).map(|line| {
                div()
                    .h(px(4.))
                    .w(relative(widths[line]))
                    .rounded_full()
                    .when(lines[line], |this| {
                        this.bg(if line == 1 {
                            theme.foreground.opacity(0.7)
                        } else {
                            theme.muted_foreground.opacity(0.5)
                        })
                    })
            }))
    };
    v_flex()
        .flex_none()
        .w(px(96.))
        .gap_1()
        .p(px(6.))
        .rounded(theme.radius)
        .bg(theme.muted)
        .child(row([true, true, true]))
        .child(row([false, true, false]))
        .child(row([true, true, false]))
        .into_any_element()
}

const TITLES: [&str; 8] = [
    "Add dynamic workflows to the editor",
    "Quick question about the sidebar",
    "Fix the flaky deploy check",
    "Rename the settings sections",
    "Speed up the build cache",
    "Review the onboarding copy",
    "Upgrade the editor to the new API",
    "Find out why the sidebar jumps when the window is resized in split view",
];

const BRANCHES: [&str; 5] = [
    "feature/editor-workflows",
    "fix/deploy-check",
    "feature/settings-rename",
    "perf/build-cache",
    "fix/sidebar-jumps-when-the-window-is-resized-in-split-view",
];

/// The statuses a sample can have; the index is what [`sample`] takes.
const STATUSES: usize = 6;

/// Sample chats: one of each status, or a new mix to try a layout on.
fn samples(seed: Option<u64>, cx: &App) -> Vec<ChatRow> {
    let Some(seed) = seed else {
        return vec![
            sample(0, 0, Some(0), "4m", cx),
            sample(3, 1, Some(2), "12m", cx),
            sample(2, 2, Some(1), "35m", cx),
            sample(6, 3, Some(3), "50m", cx),
            sample(7, 4, Some(4), "5h", cx),
            sample(1, 5, None, "2d", cx),
        ];
    };
    let mut state = seed;
    // splitmix64: one seed gives one mix, so a redraw keeps the rows.
    let mut next = move |below: usize| {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((mixed ^ (mixed >> 31)) % below as u64) as usize
    };
    let mut titles: Vec<usize> = (0..TITLES.len()).collect();
    for at in (1..titles.len()).rev() {
        titles.swap(at, next(at + 1));
    }
    titles
        .into_iter()
        .map(|title| {
            let status = next(STATUSES);
            let branch = (next(10) < 7).then(|| next(BRANCHES.len()));
            let age = ["3m", "18m", "2h", "9h", "1d", "3d"][next(6)];
            sample(title, status, branch, age, cx)
        })
        .collect()
}

fn sample(title: usize, status: usize, branch: Option<usize>, age: &str, cx: &App) -> ChatRow {
    let palette = theme::palette(cx);
    let (label, icon, color) = match status {
        0 => ("Working 4m", IconName::CircleDashed, palette.info),
        1 => ("Approval", IconName::ShieldAlert, palette.warning),
        2 => ("Done", IconName::CircleCheck, palette.added),
        3 => ("Limited", IconName::CircleAlert, palette.warning),
        4 => ("Failed", IconName::CircleAlert, cx.theme().danger),
        _ => ("", IconName::Circle, palette.info),
    };
    let projects = ["harbor", "website"];
    ChatRow {
        title: TITLES[title].into(),
        project: projects[title % projects.len()].into(),
        branch: branch.map(|branch| BRANCHES[branch].into()),
        worktree: title.is_multiple_of(2),
        terminals: usize::from(status == 0),
        subagents: if status == 0 { title % 3 } else { 0 },
        provider: Some(["claude-code", "codex"][title % 2].into()),
        pinned: title == 0,
        draft: title == 5,
        status: (!label.is_empty()).then(|| RowStatus {
            label: label.into(),
            icon,
            color,
        }),
        time: SharedString::from(age.to_owned()),
        recedes: matches!(status, 0 | 5),
        ..ChatRow::default()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, base::Root, point, size, test::TestWindowExt as _};
    use perihelion_engine::Engine;

    use super::*;

    #[test]
    fn a_drop_lands_before_the_item_right_of_the_pointer() {
        let chip = |x: f32, y: f32| Bounds::new(point(px(x), px(y)), size(px(40.), px(28.)));
        let lane = |y: f32| Bounds::new(point(px(0.), px(y)), size(px(400.), px(44.)));
        let geometry = Geometry {
            lanes: vec![(RowLine::Top, lane(0.)), (RowLine::Hidden, lane(50.))],
            items: vec![
                ((RowLine::Top, 0), chip(60., 8.)),
                ((RowLine::Top, 1), chip(110., 8.)),
                ((RowLine::Top, 2), chip(160., 8.)),
            ],
        };
        let at = |x: f32, y: f32| point(px(x), px(y));
        let icon = |from, at| geometry.target(from, RowItem::ProjectIcon, at);
        assert_eq!(
            icon((RowLine::Hidden, 0), at(70., 20.)),
            Some((RowLine::Top, 0))
        );
        assert_eq!(
            icon((RowLine::Hidden, 0), at(140., 20.)),
            Some((RowLine::Top, 2))
        );
        // The dragged item itself does not count.
        assert_eq!(
            icon((RowLine::Top, 0), at(140., 20.)),
            Some((RowLine::Top, 1))
        );
        assert_eq!(
            icon((RowLine::Top, 0), at(90., 70.)),
            Some((RowLine::Hidden, 0))
        );
        assert_eq!(icon((RowLine::Top, 0), at(90., 200.)), None);
        assert_eq!(
            geometry.target((RowLine::Top, 1), RowItem::Title, at(90., 70.)),
            None
        );
    }

    #[gpui_kit::test]
    fn arrows_move_an_item_and_the_choice_is_saved(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut settings = None;
        let window = cx.open_window(size(px(1200.), px(1050.)), |window, cx| {
            let view = cx.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            settings = Some(view.clone());
            Root::new(view, window, cx)
        });
        let settings = settings.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            settings.update(app, |this, cx| this.open_row_layout(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            window.render_frame(app);
            window.click("row-item-hidden-0", app);
        })
        .unwrap();
        let mut press = |key: &str| {
            cx.simulate_keystrokes(window.into(), key);
            engine.settings().unwrap().sidebar_row_layout
        };
        assert_eq!(press("up")["bottom"][0], "branch:wide");
        // The focus went with it.
        assert_eq!(press("right")["bottom"][1], "branch:wide");
        assert!(
            press("left down").is_empty(),
            "the default saves as nothing"
        );
    }
}
