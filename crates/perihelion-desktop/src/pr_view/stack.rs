//! GitHub stacks: where a pull request sits in one, going to the other layers, "Merge stack"
//! and "Rebase stack". Both ask first, naming the layers, and act on the heads named there.

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _, h_flex, popover::Popover, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window,
    div, prelude::FluentBuilder as _, px,
};
use perihelion_git::{
    LayerState, MergeMethod, PrDetail, PrStack, PrState, RepoId, StackLayer, StackMerge, StackPlace,
};

use super::actions::Row;
use super::header::state_look;
use super::{Load, PrView, error_text};
use crate::motion::Button;
use crate::theme;

const GONE: &str = "This pull request is no longer in a stack.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Act {
    Merge,
    Rebase,
}

/// What the dialog asked about.
#[derive(Clone)]
struct Asked {
    repository: RepoId,
    number: u64,
    stack: u64,
    act: Act,
    method: MergeMethod,
    /// The layers named in the dialog, at the heads it was about.
    heads: Vec<(u64, String)>,
}

#[derive(Default)]
pub(super) struct Stack {
    /// The pull request `found` is of.
    of: Option<u64>,
    found: Option<PrStack>,
    /// Why the last read failed; what was found before stays on screen, unusable.
    error: Option<SharedString>,
    menu_open: bool,
    running: Option<(u64, Act)>,
    /// The places of the listed pull requests that are in a stack.
    pub(super) places: HashMap<u64, StackPlace>,
    /// The list row whose stack is open, and what was read of it.
    peek: Option<(u64, Load<Option<PrStack>>)>,
    peek_task: Option<Task<()>>,
}

impl Stack {
    /// Takes the answer read with the detail of pull request `number`.
    pub(super) fn show(&mut self, number: u64, found: Result<Option<PrStack>, String>) {
        match found {
            Ok(found) => {
                self.found = found;
                self.error = None;
            }
            Err(error) => {
                if self.of != Some(number) {
                    self.found = None;
                }
                self.error = Some(error.into());
            }
        }
        self.of = Some(number);
    }

    /// Forgets the pull request shown; the list and a running action stay.
    pub(super) fn reset(&mut self) {
        self.of = None;
        self.found = None;
        self.error = None;
        self.menu_open = false;
    }

    /// Whether merging just this pull request is not offered: it is in a stack, or whether it
    /// is in one is not known.
    pub(super) fn owns_merge(&self) -> bool {
        self.found.is_some() || self.error.is_some()
    }

    pub(super) fn busy(&self) -> bool {
        self.running.is_some()
    }
}

fn count(layers: usize) -> String {
    if layers == 1 {
        "1 pull request".into()
    } else {
        format!("{layers} pull requests")
    }
}

fn layer_state(layer: &StackLayer) -> PrState {
    match layer.state {
        LayerState::Merged => PrState::Merged,
        LayerState::Closed => PrState::Closed,
        LayerState::Open if layer.draft => PrState::Draft,
        LayerState::Open => PrState::Open,
    }
}

/// The state icon, the title, then `#n · branch · state`.
fn layer_line(layer: &StackLayer, cx: &gpui_kit::App) -> gpui_kit::Div {
    let (icon, color, word) = state_look(layer_state(layer), cx);
    let title = if layer.title.is_empty() {
        layer.branch.clone()
    } else {
        layer.title.clone()
    };
    h_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .items_center()
        .child(Icon::new(icon).xsmall().text_color(color))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().text_sm().truncate().child(title))
                .child(
                    div()
                        .text_xs()
                        .truncate()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "#{} \u{b7} {} \u{b7} {word}",
                            layer.number, layer.branch
                        )),
                ),
        )
}

impl PrView {
    /// The layers, top first, then the base. A press shows that pull request.
    fn layer_rows(
        &self,
        stack: &PrStack,
        current: u64,
        repository: &RepoId,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = stack
            .layers
            .iter()
            .rev()
            .map(|layer| {
                let (number, repository) = (layer.number, repository.clone());
                let (_, _, word) = state_look(layer_state(layer), cx);
                Button::new(("pr-layer", number as usize))
                    .ghost()
                    .small()
                    .w_full()
                    .h_auto()
                    .py_1()
                    .px_2()
                    .accessibility_label(format!("#{number} {}, {word}", layer.title))
                    .child(layer_line(layer, cx).when(number == current, |line| {
                        line.child(Icon::new(IconName::Check).xsmall())
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.stack.menu_open = false;
                        this.stack.peek = None;
                        this.show_of(Some(repository.clone()), number, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        rows.push(
            div()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("\u{21b3} {}", stack.base))
                .into_any_element(),
        );
        rows
    }

    /// The header's controls of a stacked pull request.
    pub(super) fn render_stack(
        &self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let number = detail.info.number;
        let Some((found, position)) = self
            .stack
            .found
            .as_ref()
            .and_then(|found| Some((found, found.position(number)?)))
        else {
            let retry = self.stack.error.clone().map(|error| {
                Button::new("pr-stack-retry")
                    .ghost()
                    .xsmall()
                    .label("Retry stack lookup")
                    .tooltip(error)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_all(cx)))
                    .into_any_element()
            });
            return retry.into_iter().collect();
        };
        let size = found.layers.len();
        let stale = self.stack.error.is_some();
        let owner = cx.entity();
        let trigger = Button::new("pr-stack")
            .ghost()
            .xsmall()
            .icon(if stale {
                IconName::TriangleAlert
            } else {
                IconName::Layers
            })
            .label(format!("{position}/{size}"))
            .accessibility_label(format!(
                "Stack {}, layer {position} of {size}",
                found.number
            ))
            .tooltip(format!(
                "View stack #{}, layer {position} of {size}",
                found.number
            ));
        let mut controls = vec![
            Popover::new("pr-stack-menu")
                .anchor(gpui_kit::Anchor::TopRight)
                .open(self.stack.menu_open)
                .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                    this.stack.menu_open = *open;
                    cx.notify();
                }))
                .trigger(trigger)
                .content(move |_, _, cx| owner.update(cx, |this, cx| this.stack_menu(number, cx)))
                .into_any_element(),
        ];
        let open = found.layers[position - 1].state == LayerState::Open;
        if open && detail.can_write && self.merge_method(detail).is_some() {
            let layers = found.merge_layers(number).len();
            let running = self.stack.running == Some((number, Act::Merge));
            controls.push(
                Button::new("pr-stack-merge")
                    .primary()
                    .xsmall()
                    .icon(IconName::GitMerge)
                    .loading(running)
                    .disabled(self.busy(cx) || stale || !found.can_merge_through(number))
                    .when(!self.compact(), |this| this.label("Merge stack"))
                    .accessibility_label("Merge stack")
                    .tooltip(format!(
                        "Merge stack through #{number} into {} ({})",
                        found.base,
                        count(layers)
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.ask_stack(number, Act::Merge, window, cx)
                    }))
                    .into_any_element(),
            );
        }
        controls
    }

    fn stack_menu(&mut self, number: u64, cx: &mut Context<Self>) -> AnyElement {
        let (Load::Ready(detail), Some(found)) = (&self.detail, self.stack.found.clone()) else {
            return div().child(GONE).into_any_element();
        };
        let detail = detail.clone();
        let muted = cx.theme().muted_foreground;
        let stale = self.stack.error.clone();
        let header = h_flex()
            .px_2()
            .py_1()
            .justify_between()
            .text_xs()
            .font_medium()
            .child(format!("Stack #{}", found.number))
            .when(stale.is_some(), |this| {
                this.child(div().text_color(muted).child("May be stale"))
            });
        let mut rows = vec![header.into_any_element()];
        if stale.is_some() {
            rows.push(
                Row::new(
                    "pr-stack-refresh",
                    "Retry stack refresh",
                    IconName::RefreshCw,
                )
                .render(cx, |this, _, cx| this.refresh_all(cx)),
            );
        }
        rows.extend(self.layer_rows(&found, number, &detail.repository, cx));
        if detail.can_write {
            let blocked = self.busy(cx) || stale.is_some();
            let merging = found.merge_layers(number);
            let selected = found
                .position(number)
                .map(|position| found.layers[position - 1].state);
            rows.push(
                div()
                    .h(px(1.))
                    .my_1()
                    .bg(cx.theme().border)
                    .into_any_element(),
            );
            if selected == Some(LayerState::Open) && self.merge_method(&detail).is_some() {
                rows.push(
                    Row::new(
                        "pr-stack-menu-merge",
                        format!("Merge stack ({})", merging.len()),
                        IconName::GitMerge,
                    )
                    .disabled(blocked || !found.can_merge_through(number))
                    .render(cx, move |this, window, cx| {
                        this.stack.menu_open = false;
                        this.ask_stack(number, Act::Merge, window, cx);
                    }),
                );
            }
            rows.push(
                Row::new("pr-stack-menu-rebase", "Rebase stack", IconName::RefreshCw)
                    .disabled(blocked || !found.can_rebase())
                    .render(cx, move |this, window, cx| {
                        this.stack.menu_open = false;
                        this.ask_stack(number, Act::Rebase, window, cx);
                    }),
            );
            if merging
                .iter()
                .any(|layer| layer.state != LayerState::Open || layer.draft)
            {
                rows.push(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(muted)
                        .child("Every layer being merged must be open and ready for review.")
                        .into_any_element(),
                );
            }
        }
        v_flex()
            .id("pr-stack-list")
            .w(px(300.))
            .max_h(px(440.))
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    /// Asks in a dialog that names every layer and branch the action changes.
    pub(super) fn ask_stack(
        &mut self,
        number: u64,
        act: Act,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Load::Ready(detail), Some(found)) = (&self.detail, &self.stack.found) else {
            return;
        };
        if detail.info.number != number || self.busy(cx) || self.stack.error.is_some() {
            return;
        }
        let layers: Vec<StackLayer> = match act {
            Act::Merge if found.can_merge_through(number) => found.merge_layers(number),
            Act::Rebase if found.can_rebase() => found.unmerged(),
            _ => return,
        }
        .into_iter()
        .cloned()
        .collect();
        let method = match (act, self.merge_method(detail)) {
            (Act::Merge, None) => return,
            (_, method) => method.unwrap_or(MergeMethod::Merge),
        };
        // This pull request goes at the head the reader was shown, whatever the stack read
        // after it says; a head that moved is then refused.
        let seen = self.head(detail);
        let heads: Vec<(u64, String)> = layers
            .iter()
            .map(|layer| {
                let head = if layer.number == number {
                    &seen
                } else {
                    &layer.head
                };
                (layer.number, head.clone())
            })
            .collect();
        let base = found.base.clone();
        let (title, text, ok) = match act {
            Act::Merge => (
                format!("Merge {}?", count(layers.len())),
                format!(
                    "Merge #{number} and its unmerged layers below into {base} using {}. GitHub \
                     checks their rules before merging or queueing them and rebases the \
                     remaining stack after merging.",
                    match method {
                        MergeMethod::Squash => "squash",
                        MergeMethod::Rebase => "rebase",
                        _ => "merge",
                    }
                ),
                "Merge stack",
            ),
            Act::Rebase => (
                format!("Rebase {}?", count(layers.len())),
                format!(
                    "Rebase the remote branches from bottom to top onto {base}. This rewrites \
                     branch history and may restart checks. If a layer fails, earlier updates \
                     remain."
                ),
                "Rebase stack",
            ),
        };
        let asked = Asked {
            repository: detail.repository.clone(),
            number,
            stack: found.number,
            act,
            method,
            heads,
        };
        let owner = cx.entity().downgrade();
        crate::motion::alert(window, cx, move |alert, _, cx| {
            let (owner, asked) = (owner.clone(), asked.clone());
            let list = v_flex()
                .id("pr-stack-confirm")
                .max_h(px(200.))
                .overflow_y_scroll()
                .gap_1()
                .children(layers.iter().map(|layer| {
                    layer_line(layer, cx)
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .bg(theme::palette(cx).inset)
                }));
            alert
                .title(title.clone())
                .description(v_flex().gap_2().child(text.clone()).child(list))
                .confirm()
                .ok_text(ok)
                .on_ok(move |_, _, cx| {
                    let asked = asked.clone();
                    let _ = owner.update(cx, |this, cx| this.run_stack(asked, cx));
                    true
                })
        });
    }

    fn run_stack(&mut self, asked: Asked, cx: &mut Context<Self>) {
        let Asked {
            repository,
            number,
            stack,
            act,
            method,
            heads,
        } = asked;
        if self.busy(cx) {
            return;
        }
        self.stack.running = Some((number, act));
        let doing = match act {
            Act::Merge => "Merging stack\u{2026}",
            Act::Rebase => "Rebasing stack\u{2026}",
        };
        self.status = Some((Some(number), false, doing.into()));
        let dir = self.worktree.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    match act {
                        Act::Merge => perihelion_git::merge_stack(
                            &dir,
                            &repository,
                            number,
                            stack,
                            method,
                            &heads,
                        )
                        .map(|how| match how {
                            StackMerge::Merged => "Stack merged.",
                            StackMerge::Queued => "GitHub added the stack to its merge queue.",
                        }),
                        Act::Rebase => {
                            perihelion_git::rebase_stack(&dir, &repository, stack, &heads)
                                .map(|()| "Stack rebased.")
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.stack.running = None;
                this.status = Some(match result {
                    Ok(done) => (Some(number), false, done.into()),
                    Err(error) => {
                        let what = match act {
                            Act::Merge => "Could not merge the stack",
                            Act::Rebase => "Could not rebase the stack",
                        };
                        let error = error_text(error);
                        (Some(number), true, format!("{what}: {error}").into())
                    }
                });
                this.refresh_all(cx);
            });
        })
        // Sent is sent: the answer is taken even when the view is gone.
        .detach();
        cx.notify();
    }

    /// The `2/3` of a list row, which opens its stack.
    pub(super) fn render_place(
        &self,
        number: u64,
        repository: Option<RepoId>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let place = *self.stack.places.get(&number)?;
        let repository = repository?;
        let label = format!(
            "Stack {}, layer {} of {}",
            place.number, place.position, place.size
        );
        let trigger = Button::new(("pr-place", number as usize))
            .ghost()
            .xsmall()
            .flex_none()
            .icon(IconName::Layers)
            .label(format!("{}/{}", place.position, place.size))
            .accessibility_label(label)
            .tooltip(format!(
                "View stack #{}, layer {} of {}",
                place.number, place.position, place.size
            ));
        let owner = cx.entity();
        let of = repository.clone();
        Some(
            Popover::new(ElementId::from(("pr-place-menu", number as usize)))
                .anchor(gpui_kit::Anchor::TopRight)
                .open(matches!(&self.stack.peek, Some((open, _)) if *open == number))
                .on_open_change(cx.listener(move |this, open: &bool, _, cx| {
                    if *open {
                        this.peek_stack(of.clone(), number, cx);
                    } else {
                        this.stack.peek = None;
                        cx.notify();
                    }
                }))
                .trigger(trigger)
                .content(move |_, _, cx| {
                    let repository = repository.clone();
                    owner.update(cx, |this, cx| this.peek_menu(number, &repository, cx))
                })
                .into_any_element(),
        )
    }

    /// Reads the stack of a list row, when it is opened.
    fn peek_stack(&mut self, repository: RepoId, number: u64, cx: &mut Context<Self>) {
        self.stack.peek = Some((number, Load::Loading));
        let dir = self.worktree.clone();
        self.stack.peek_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(
                    async move { perihelion_git::pr_stack(&dir, &repository, number) },
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some((of, load)) = &mut this.stack.peek
                    && *of == number
                {
                    *load = match result {
                        Ok(found) => Load::Ready(found),
                        Err(error) => Load::Failed(error_text(error).into()),
                    };
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn peek_menu(
        &mut self,
        number: u64,
        repository: &RepoId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let found = match &self.stack.peek {
            Some((of, Load::Ready(Some(found)))) if *of == number => Ok(found.clone()),
            Some((_, Load::Loading)) => Err(SharedString::from("Loading stack\u{2026}")),
            Some((_, Load::Failed(error))) => Err(error.clone()),
            _ => Err(GONE.into()),
        };
        let rows = match found {
            Ok(found) => {
                let mut rows = vec![
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .font_medium()
                        .child(format!("Stack #{}", found.number))
                        .into_any_element(),
                ];
                rows.extend(self.layer_rows(&found, number, repository, cx));
                rows
            }
            Err(text) => vec![div().px_2().py_1().text_sm().child(text).into_any_element()],
        };
        v_flex()
            .id("pr-place-list")
            .w(px(300.))
            .max_h(px(360.))
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }
}
