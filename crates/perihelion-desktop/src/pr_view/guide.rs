//! The Guide tab: T3 Code's review guide, a tour of the change. One stop at a time, with the
//! lines it is about, its notes and questions. The engine writes and keeps the guide; this
//! draws it and reuses the Code tab's diff and line box.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _,
    button::ButtonVariants as _,
    diff::{Diff, DiffFile, DiffHunkSeparator, DiffLinePosition, DiffMode, DiffSide, DiffState},
    h_flex,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div, prelude::FluentBuilder as _,
    px,
};
use perihelion_engine::{GuideRun, GuideStop, GuideTarget, ReviewGuide, ask_stop_prompt};
use perihelion_git::{PrState, RepoId, excerpt_patch};

use super::{DetailTab, Load, PrView};
use crate::motion::Button;
use crate::theme;

/// Lines shown around the ones a stop is about.
const AROUND: usize = 3;
/// From this width the stops are listed beside the tour; below it they fold away.
const RAIL_FROM: f32 = 896.;
/// The tallest a whole file is drawn before it scrolls.
const FILE_MAX_H: f32 = 420.;
/// A file with more changed lines than this is read on the Code tab.
const LARGE_FILE: u32 = 5_000;
/// How often a running guide is looked at.
const POLL: Duration = Duration::from_secs(1);

/// One diff of the tour, and how many rows it has to be given room for.
type Cut = (Entity<DiffState>, usize);

/// The Guide tab of one pull request.
pub(super) struct Guide {
    /// Whose guide this is.
    of: Option<(RepoId, u64)>,
    pub(super) guide: Option<Arc<ReviewGuide>>,
    pub(super) run: Option<GuideRun>,
    /// Why a run could not be started.
    error: Option<SharedString>,
    pub(super) stop: usize,
    pub(super) seen: HashSet<usize>,
    stops_open: bool,
    details_open: bool,
    /// The diffs of the stop on screen, by excerpt; `None` while being cut.
    pub(super) excerpts: Vec<Option<Cut>>,
    /// The other files of the stop that are open.
    files: HashMap<String, Option<Cut>>,
    /// What `excerpts` was cut for: the stop, the diff and the guide.
    drawn: Option<(usize, u64, i64)>,
    scroll: ScrollHandle,
    pub(super) focus: FocusHandle,
    task: Task<()>,
}

impl Guide {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            of: None,
            guide: None,
            run: None,
            error: None,
            stop: 0,
            seen: HashSet::new(),
            stops_open: false,
            details_open: false,
            excerpts: Vec::new(),
            files: HashMap::new(),
            drawn: None,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            task: Task::ready(()),
        }
    }

    /// Forgets the guide, for another pull request.
    pub(super) fn reset(&mut self) {
        self.of = None;
        self.guide = None;
        self.run = None;
        self.error = None;
        self.details_open = false;
        self.start_over();
        self.task = Task::ready(());
    }

    fn start_over(&mut self) {
        self.seen.clear();
        self.stop = 0;
        self.stops_open = false;
        self.leave_stop();
    }

    fn leave_stop(&mut self) {
        self.excerpts.clear();
        self.files.clear();
        self.drawn = None;
        self.scroll = ScrollHandle::new();
    }

    /// Takes what the engine holds; a rewritten guide is read from its start.
    pub(super) fn take(&mut self, guide: Option<ReviewGuide>, run: Option<GuideRun>) {
        let written = |guide: Option<&ReviewGuide>| guide.map(|g| (g.written_at, g.head.clone()));
        if written(self.guide.as_deref()) != written(guide.as_ref()) {
            self.guide = guide.map(Arc::new);
            self.start_over();
        }
        self.run = run;
    }

    fn running(&self) -> bool {
        under_way(self.run.as_ref())
    }
}

/// Being written, or in line for it.
fn under_way(run: Option<&GuideRun>) -> bool {
    matches!(run, Some(GuideRun::Waiting | GuideRun::Running))
}

/// "3 files", or what a stop with none is.
fn subline(stop: &GuideStop) -> String {
    let count = stop
        .excerpts
        .iter()
        .map(|e| &e.path)
        .chain(stop.files.iter().map(|f| &f.path))
        .collect::<HashSet<_>>()
        .len();
    match count {
        0 => "Context, no code".to_string(),
        1 => "1 file".to_string(),
        n => format!("{n} files"),
    }
}

/// The letter a note is told apart by: A to Z, then AA.
fn marker(mut index: usize) -> String {
    let mut marker = Vec::new();
    loop {
        marker.push(char::from(b'A' + (index % 26) as u8));
        if index < 26 {
            break;
        }
        index = index / 26 - 1;
    }
    marker.into_iter().rev().collect()
}

/// The diff of `patch`, with the rows it takes. Blocking.
fn cut(patch: &str) -> Option<(DiffFile, usize)> {
    let at = patch.find("\n@@ ")? + 1;
    // Each hunk header draws as one thin separator, counted as a row.
    let rows = patch[at..].lines().count();
    let file = DiffFile::parse(patch).ok()?.into_iter().next()?;
    Some((file, rows))
}

impl PrView {
    /// Reads the saved guide and its run, and looks again while one is being written.
    pub(super) fn load_guide(&mut self, cx: &mut Context<Self>) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        if !self.guides_on {
            return;
        }
        let of = (detail.repository.clone(), detail.info.number);
        if self.guide.of.as_ref() != Some(&of) {
            self.guide.reset();
            self.guide.of = Some(of.clone());
        }
        let engine = self.engine.clone();
        self.guide.task = cx.spawn(async move |this, cx| {
            loop {
                let (engine, (repo, number)) = (engine.clone(), of.clone());
                let (guide, run) = cx
                    .background_spawn(async move {
                        // The run first: one that just ended has saved its guide by now.
                        let run = engine.review_guide_run(&repo, number);
                        (engine.review_guide(&repo, number).ok().flatten(), run)
                    })
                    .await;
                let running = under_way(run.as_ref());
                let landed = this.update(cx, |this, cx| {
                    this.guide.take(guide, run);
                    cx.notify();
                });
                if landed.is_err() || !running {
                    break;
                }
                cx.background_executor().timer(POLL).await;
            }
        });
    }

    /// "Write guide", "Try again", "Rewrite".
    pub(super) fn write_guide(&mut self, cx: &mut Context<Self>) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        if self.guide.running() {
            return;
        }
        let number = detail.info.number;
        let target = GuideTarget {
            dir: self.worktree.clone(),
            repo: detail.repository.clone(),
            number,
            project: None,
        };
        let engine = self.engine.clone();
        let before = self.guide.guide.as_ref().map(|guide| guide.written_at);
        self.guide.run = Some(GuideRun::Running);
        self.guide.error = None;
        self.guide.task = Task::ready(());
        let repo = target.repo.clone();
        // It goes on when the pull request is left, so it can say that it is done.
        cx.spawn(async move |this, cx| {
            let start = engine.clone();
            let started = cx
                .background_spawn(async move { start.start_review_guide(target) })
                .await;
            let same = |this: &PrView| {
                this.guide
                    .of
                    .as_ref()
                    .is_some_and(|(r, n)| *r == repo && *n == number)
            };
            if let Err(error) = started {
                let _ = this.update(cx, |this, cx| {
                    if same(this) {
                        this.guide.run = None;
                        this.guide.error = Some(error.to_string().into());
                        cx.notify();
                    }
                });
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if same(this) {
                    this.load_guide(cx);
                }
            });
            let done = loop {
                cx.background_executor().timer(POLL).await;
                let (engine, repo) = (engine.clone(), repo.clone());
                let ended = cx
                    .background_spawn(async move {
                        let body = match engine.review_guide_run(&repo, number) {
                            Some(GuideRun::Waiting | GuideRun::Running) => return None,
                            Some(GuideRun::Failed(_)) => {
                                Some(format!("Could not write the review guide for #{number}."))
                            }
                            // Saved, or cancelled.
                            None => engine
                                .review_guide(&repo, number)
                                .ok()
                                .flatten()
                                .filter(|guide| Some(guide.written_at) != before)
                                .map(|_| format!("The review guide for #{number} is ready.")),
                        };
                        Some(body.and_then(|body| Some((body, engine.settings().ok()?))))
                    })
                    .await;
                if let Some(done) = ended {
                    break done;
                }
            };
            let Some((body, settings)) = done else {
                return;
            };
            cx.update(|cx| {
                use crate::notifications::{NoticeKind, allows_automatic, post};
                if allows_automatic(cx, &settings, NoticeKind::Other) {
                    post(cx, &engine, &settings, &body);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn cancel_guide(&mut self, cx: &mut Context<Self>) {
        if let Some((repo, number)) = self.guide.of.clone() {
            let engine = self.engine.clone();
            // Read again once the run is gone.
            self.guide.task = Task::ready(());
            cx.spawn(async move |this, cx| {
                cx.background_spawn(async move { engine.cancel_review_guide(&repo, number) })
                    .await;
                let _ = this.update(cx, |this, cx| this.load_guide(cx));
            })
            .detach();
        }
        self.guide.run = None;
        cx.notify();
    }

    /// Goes to stop `to`; the ones moved past are read.
    pub(super) fn go_to_stop(&mut self, to: usize, cx: &mut Context<Self>) {
        let Some(guide) = &self.guide.guide else {
            return;
        };
        if to >= guide.stops.len() || to == self.guide.stop {
            return;
        }
        if to > self.guide.stop {
            self.guide.seen.insert(self.guide.stop);
        }
        self.guide.stop = to;
        self.guide.stops_open = false;
        self.guide.leave_stop();
        cx.notify();
    }

    /// J and K, unless a text field has the keys.
    fn guide_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.modifiers.modified()
            || window
                .context_stack()
                .iter()
                .any(|context| context.contains("Input"))
        {
            return;
        }
        let to = match key.key.as_str() {
            "j" => self.guide.stop + 1,
            "k" => match self.guide.stop.checked_sub(1) {
                Some(to) => to,
                None => return,
            },
            _ => return,
        };
        self.go_to_stop(to, cx);
        cx.stop_propagation();
    }

    /// Opens `path` on the Code tab, on all commits.
    fn open_in_code(&mut self, path: &str, cx: &mut Context<Self>) {
        self.code.commit = None;
        self.reveal_file(path, cx);
        self.reading.tab = DetailTab::Code;
        cx.notify();
    }

    /// Cuts the diffs of the stop on screen out of the loaded diff.
    fn draw_stop(&mut self, stop: &GuideStop, written: i64, cx: &mut Context<Self>) {
        if !matches!(self.code.load, Load::Ready(_)) {
            return;
        }
        let key = (self.guide.stop, self.code.revision, written);
        if self.guide.drawn == Some(key) {
            return;
        }
        self.guide.drawn = Some(key);
        self.guide.files.clear();
        self.guide.excerpts = vec![None; stop.excerpts.len()];
        let wanted: Vec<_> = stop
            .excerpts
            .iter()
            .map(|e| {
                let section = self.code.shown.sections.get(&e.path).cloned();
                (section, e.old_side, e.start, e.end)
            })
            .collect();
        cx.spawn(async move |this, cx| {
            let cuts = cx
                .background_spawn(async move {
                    wanted
                        .into_iter()
                        .map(|(section, old, start, end)| {
                            cut(&excerpt_patch(&section?, old, start, end, AROUND)?)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.guide.drawn != Some(key) {
                    return;
                }
                this.guide.excerpts = cuts
                    .into_iter()
                    // A file the diff does not have keeps its place, with no rows.
                    .map(|cut| Some(diff_state(cut, cx)))
                    .collect();
                cx.notify();
            });
        })
        .detach();
    }

    /// Shows or hides the diff of one of the stop's other files.
    fn toggle_guide_file(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.guide.files.remove(path).is_some() {
            cx.notify();
            return;
        }
        self.guide.files.insert(path.to_string(), None);
        let section = self.code.shown.sections.get(path).cloned();
        let path = path.to_string();
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { cut(&section?) }).await;
            let _ = this.update(cx, |this, cx| {
                let state = diff_state(found, cx);
                if let Some(open) = this.guide.files.get_mut(&path) {
                    *open = Some(state);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn ask_stop(&mut self, question: &str, cx: &mut Context<Self>) {
        let (Load::Ready(detail), Some(guide)) = (&self.detail, &self.guide.guide) else {
            return;
        };
        let Some(stop) = guide.stops.get(self.guide.stop) else {
            return;
        };
        let lines: Vec<(&str, bool, u32, u32)> = stop
            .excerpts
            .iter()
            .map(|e| (e.path.as_str(), e.old_side, e.start, e.end))
            .collect();
        let prompt = ask_stop_prompt(
            &Self::pr_ref(detail),
            self.guide.stop,
            &stop.title,
            &stop.summary,
            stop.attention.as_ref().map(|a| a.note.as_str()),
            &lines,
            question,
        );
        self.add_to_chat(prompt, cx);
    }

    pub(super) fn render_guide(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The excerpts are cut out of the diff the Code tab reads.
        self.ensure_diff(cx);
        let body = match self.guide.guide.clone() {
            Some(guide) if !guide.stops.is_empty() => self.render_tour(&guide, window, cx),
            _ => self.render_no_guide(cx),
        };
        v_flex()
            .id("pr-guide")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .track_focus(&self.guide.focus)
            .on_key_down(cx.listener(Self::guide_key))
            .children(self.render_guide_banner(cx))
            .child(body)
            .into_any_element()
    }

    /// Writing, not written yet, or failed.
    fn render_no_guide(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let running = self.guide.running();
        let why: Option<SharedString> = match &self.guide.run {
            Some(GuideRun::Failed(why)) => Some(why.clone().into()),
            _ => self.guide.error.clone(),
        };
        let waiting = self.guide.run == Some(GuideRun::Waiting);
        let (title, text) = if waiting {
            (
                "Waiting to write a review guide",
                "Three guides are being written. This one starts when one of them is done. You \
                 can leave; you will be told when it is ready.",
            )
        } else if running {
            (
                "Writing a review guide",
                "An agent is reading the change. A large one takes a few minutes. You can leave; \
                 you will be told when it is ready.",
            )
        } else if why.is_some() {
            (
                "Could not write a review guide",
                "Check the review guide model in Settings → Source control & issues.",
            )
        } else {
            (
                "No review guide yet",
                "A guide is a tour of the change: stops through the code in reading order, with \
                 the calls only a maintainer can make.",
            )
        };
        let button = if running {
            h_flex()
                .gap_2()
                .child(Spinner::new().small())
                .child(div().text_xs().text_color(muted).child(if waiting {
                    "Waiting..."
                } else {
                    "Reading the change..."
                }))
                .child(
                    Button::new("pr-guide-cancel")
                        .outline()
                        .xsmall()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_guide(cx))),
                )
                .into_any_element()
        } else {
            Button::new("pr-guide-write")
                .primary()
                .small()
                .icon(IconName::ScrollText)
                .label(if why.is_some() {
                    "Try again"
                } else {
                    "Write guide"
                })
                .on_click(cx.listener(|this, _, _, cx| this.write_guide(cx)))
                .into_any_element()
        };
        let details = why.map(|why| {
            let open = self.guide.details_open;
            v_flex()
                .items_center()
                .gap_1()
                .child(
                    Button::new("pr-guide-details")
                        .ghost()
                        .xsmall()
                        .icon(chevron(open))
                        .label("Technical details")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.guide.details_open = !this.guide.details_open;
                            cx.notify();
                        })),
                )
                .when(open, |this| {
                    this.child(div().text_xs().text_color(muted).child(why))
                })
        });
        v_flex()
            .id("pr-guide-empty")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .text_center()
            .child(div().text_base().child(title))
            .child(
                div()
                    .max_w(px(420.))
                    .text_sm()
                    .text_color(muted)
                    .child(text),
            )
            .child(button)
            .children(details)
            .into_any_element()
    }

    /// Over the tour: a rewrite under way or failed, or a guide older than the last push.
    fn render_guide_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let guide = self.guide.guide.as_ref()?;
        let Load::Ready(detail) = &self.detail else {
            return None;
        };
        let (text, color, rewrite) = match (&self.guide.run, &self.guide.error) {
            (Some(GuideRun::Waiting), _) => (
                "Waiting for another guide to finish before rewriting this one.".to_string(),
                cx.theme().muted_foreground,
                false,
            ),
            (Some(GuideRun::Running), _) => (
                "Rewriting this guide. You will be told when the new one is ready.".to_string(),
                cx.theme().muted_foreground,
                false,
            ),
            (Some(GuideRun::Failed(_)), _) => (
                "Could not rewrite this guide. Check the review guide model in Settings → Source \
                 control."
                    .to_string(),
                cx.theme().danger,
                true,
            ),
            (None, Some(error)) => (error.to_string(), cx.theme().danger, true),
            (None, None) if guide.head != detail.info.head_sha => (
                "Written before the latest push.".to_string(),
                theme::palette(cx).warning,
                true,
            ),
            _ => return None,
        };
        Some(
            h_flex()
                .flex_none()
                .gap_2()
                .px_4()
                .py_1p5()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_xs()
                .child(div().flex_1().min_w_0().text_color(color).child(text))
                .child(if rewrite {
                    Button::new("pr-guide-rewrite")
                        .outline()
                        .xsmall()
                        .label("Rewrite")
                        .on_click(cx.listener(|this, _, _, cx| this.write_guide(cx)))
                } else {
                    Button::new("pr-guide-stop-rewrite")
                        .outline()
                        .xsmall()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_guide(cx)))
                })
                .into_any_element(),
        )
    }

    fn render_tour(
        &mut self,
        guide: &ReviewGuide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let at = self.guide.stop.min(guide.stops.len() - 1);
        self.guide.stop = at;
        let stop = guide.stops[at].clone();
        self.draw_stop(&stop, guide.written_at, cx);
        let rail = self.width >= px(RAIL_FROM);
        let article = self.render_stop(guide, &stop, rail, window, cx);
        h_flex()
            .flex_1()
            .min_h_0()
            .items_start()
            .when(rail, |this| {
                this.child(
                    v_flex()
                        .id("pr-guide-rail")
                        .flex_none()
                        .w(px(240.))
                        .h_full()
                        .overflow_y_scroll()
                        .border_r_1()
                        .border_color(cx.theme().border)
                        .p_2()
                        .gap_2()
                        .aria_label("Review tour")
                        .child(
                            div()
                                .px_2()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "{} of {} read",
                                    self.guide.seen.len(),
                                    guide.stops.len()
                                )),
                        )
                        .child(self.render_stop_list(guide, cx)),
                )
            })
            .child(
                div()
                    .id("pr-guide-article")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .track_scroll(&self.guide.scroll)
                    .overflow_y_scroll()
                    .child(article),
            )
            .into_any_element()
    }

    fn render_stop_list(&self, guide: &ReviewGuide, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let palette = theme::palette(cx);
        v_flex()
            .gap_0p5()
            .children(guide.stops.iter().enumerate().map(|(ix, stop)| {
                let read = self.guide.seen.contains(&ix);
                let bullet = div()
                    .flex_none()
                    .size(px(20.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(if read {
                        palette.added
                    } else {
                        cx.theme().border
                    })
                    .text_xs()
                    .text_color(if read { palette.added } else { muted });
                let label = if read {
                    format!("Stop {}, read: {}", ix + 1, stop.title)
                } else {
                    format!("Stop {}: {}", ix + 1, stop.title)
                };
                h_flex()
                    .id(("pr-guide-rail-stop", ix))
                    .items_start()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(ix == self.guide.stop, |this| this.bg(cx.theme().accent))
                    .hover(|this| this.bg(cx.theme().accent))
                    .role(gpui_kit::Role::Button)
                    .aria_label(label)
                    .child(if read {
                        bullet.child(Icon::new(IconName::Check).size_3())
                    } else {
                        bullet.child((ix + 1).to_string())
                    })
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(div().text_sm().child(stop.title.clone()))
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .gap_1p5()
                                    .text_xs()
                                    .text_color(muted)
                                    .when(stop.attention.is_some(), |this| {
                                        this.child(
                                            div().text_color(palette.warning).child("Look closely"),
                                        )
                                    })
                                    .child(subline(stop)),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.go_to_stop(ix, cx)))
            }))
            .into_any_element()
    }

    fn render_stop(
        &mut self,
        guide: &ReviewGuide,
        stop: &GuideStop,
        rail: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let palette = theme::palette(cx);
        let at = self.guide.stop;
        let count = guide.stops.len();
        let key = format!("guide:{}:{at}", guide.written_at);
        let place = format!("Stop {} of {count}", at + 1);
        let arrows =
            h_flex()
                .gap_1()
                .child(
                    Button::new("pr-guide-previous")
                        .outline()
                        .xsmall()
                        .icon(IconName::ChevronUp)
                        .accessibility_label("Previous stop")
                        .tooltip("Previous stop (K)")
                        .disabled(at == 0)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.go_to_stop(at.saturating_sub(1), cx)
                        })),
                )
                .child(
                    Button::new("pr-guide-next")
                        .outline()
                        .xsmall()
                        .icon(IconName::ChevronDown)
                        .accessibility_label("Next stop")
                        .tooltip("Next stop (J)")
                        .disabled(at + 1 == count)
                        .on_click(cx.listener(move |this, _, _, cx| this.go_to_stop(at + 1, cx))),
                )
                .child(div().ml_1().text_xs().text_color(muted).child("J K"));
        let header = h_flex()
            .justify_between()
            .gap_2()
            .child(if rail {
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(place)
                    .into_any_element()
            } else {
                Button::new("pr-guide-stops")
                    .ghost()
                    .xsmall()
                    .icon(chevron(self.guide.stops_open))
                    .label(place)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.guide.stops_open = !this.guide.stops_open;
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .child(arrows);
        let mut column = v_flex()
            .w_full()
            .max_w(px(960.))
            .p_4()
            // The comment button floats over the last row.
            .pb_16()
            .gap_4()
            .child(header);
        if !rail && self.guide.stops_open {
            column = column.child(self.render_stop_list(guide, cx));
        }
        column = column.child(
            v_flex()
                .gap_1()
                .child(div().text_lg().child(stop.title.clone()))
                .when(!stop.summary.trim().is_empty(), |this| {
                    this.child(div().text_sm().text_color(muted).child(self.markdown(
                        format!("{key}:summary"),
                        &stop.summary,
                        cx,
                    )))
                }),
        );
        if let Some(attention) = &stop.attention {
            column = column.child(
                h_flex()
                    .items_start()
                    .gap_2()
                    .p_3()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(palette.warning)
                    .child(
                        Icon::new(IconName::Eye)
                            .size_4()
                            .text_color(palette.warning),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap_0p5()
                            .text_sm()
                            .child(match attention.kind.label() {
                                "Tradeoff" => "A tradeoff to weigh",
                                "Contract" => "A contract to check",
                                "Product call" => "A product call",
                                "Accepted risk" => "A risk to judge",
                                _ => "An accessibility call",
                            })
                            .child(div().text_color(muted).child(self.markdown(
                                format!("{key}:attention"),
                                &attention.note,
                                cx,
                            ))),
                    ),
            );
        }
        column = column.children(self.render_excerpts(stop, window, cx));
        if !stop.notes.is_empty() {
            let many = stop.notes.len();
            let notes =
                stop.notes.iter().enumerate().map(|(ix, note)| {
                    let file = note.path.rsplit('/').next().unwrap_or(&note.path);
                    h_flex()
                        .items_start()
                        .gap_2()
                        .child(
                            div()
                                .flex_none()
                                .px_1p5()
                                .rounded_full()
                                .bg(cx.theme().accent)
                                .text_xs()
                                .child(marker(ix)),
                        )
                        .child(
                            v_flex()
                                .min_w_0()
                                .child(
                                    h_flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .text_xs()
                                        .child(note.title.clone())
                                        .child(
                                            div()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_color(muted)
                                                .child(format!("{file}:{}", note.line)),
                                        ),
                                )
                                .when(!note.body.trim().is_empty(), |this| {
                                    this.child(div().text_xs().text_color(muted).child(
                                        self.markdown(format!("{key}:note:{ix}"), &note.body, cx),
                                    ))
                                }),
                        )
                        .into_any_element()
                });
            let notes: Vec<AnyElement> = notes.collect();
            column = column.child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .justify_between()
                            .text_xs()
                            .child("Notes on this stop")
                            .child(div().text_color(muted).child(if many == 1 {
                                "1 note".to_string()
                            } else {
                                format!("{many} notes")
                            })),
                    )
                    .children(notes),
            );
        }
        column = column.children(self.render_stop_files(stop, window, cx));
        if !stop.questions.is_empty() {
            column = column.child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Questions to consider"),
                    )
                    .children(stop.questions.iter().enumerate().map(|(ix, question)| {
                        let asked = question.clone();
                        h_flex()
                            .id(("pr-guide-question", ix))
                            .items_start()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|this| this.bg(cx.theme().accent))
                            .role(gpui_kit::Role::Button)
                            .aria_label(format!("Ask an agent: {question}"))
                            .text_sm()
                            .child(
                                Icon::new(IconName::MessageCircleQuestionMark)
                                    .size_4()
                                    .text_color(muted),
                            )
                            .child(div().flex_1().min_w_0().child(question.clone()))
                            .on_click(cx.listener(move |this, _, _, cx| this.ask_stop(&asked, cx)))
                    })),
            );
        }
        let open = matches!(
            &self.detail,
            Load::Ready(detail) if matches!(detail.state, PrState::Open | PrState::Draft)
        );
        let next = guide.stops.get(at + 1).map(|next| next.title.clone());
        column
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .child(
                        Button::new("pr-guide-ask")
                            .ghost()
                            .small()
                            .icon(IconName::MessageCircleQuestionMark)
                            .label("Ask about this stop")
                            .on_click(cx.listener(|this, _, _, cx| this.ask_stop("", cx))),
                    )
                    .children(match next {
                        Some(title) => Some(
                            Button::new("pr-guide-onward")
                                .outline()
                                .small()
                                .label(format!("Next: {title}"))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.go_to_stop(at + 1, cx)),
                                ),
                        ),
                        None => open.then(|| {
                            Button::new("pr-guide-finish")
                                .primary()
                                .small()
                                .label("Finish review")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.guide.seen.insert(at);
                                    this.reading.composer_open = true;
                                    this.reading.review_mode = true;
                                    cx.notify();
                                }))
                        }),
                    }),
            )
            .into_any_element()
    }

    /// The lines the stop is about, each with the box for a comment on them.
    fn render_excerpts(
        &mut self,
        stop: &GuideStop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(number) = self.shown_number() else {
            return Vec::new();
        };
        let muted = cx.theme().muted_foreground;
        // Line comments are written on the commit that was on screen.
        let writable = matches!(
            (&self.code.load, &self.code.asked),
            (Load::Ready(diff), Some(wanted)) if diff.head == wanted.sha
        );
        // Waiting comments of this diff, so one written here is seen to be kept.
        let drafts = match (&self.code.load, self.shared.get(&number)) {
            (Load::Ready(diff), Some((shared, _))) => shared
                .read(cx)
                .drafts
                .comments
                .iter()
                .filter(|draft| draft.head == diff.head)
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
        let at = |path: &str, old: bool, line: u32| {
            let side = if old {
                DiffSide::Original
            } else {
                DiffSide::Modified
            };
            DiffLinePosition::new(path.to_string(), side, line as usize)
        };
        let boxed = self.line_boxes.get(&number).map(|open| {
            let draft = &open.draft;
            at(&draft.path, draft.old_side, draft.line)
        });
        let mut placed = false;
        let mut out = Vec::new();
        for (ix, excerpt) in stop.excerpts.iter().enumerate() {
            let lines = if excerpt.start == excerpt.end {
                format!("Line {}", excerpt.start)
            } else {
                format!("Lines {}-{}", excerpt.start, excerpt.end)
            };
            let removed = if excerpt.old_side { ", removed" } else { "" };
            let path = excerpt.path.clone();
            let header = h_flex()
                .gap_2()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_xs()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(excerpt.path.clone()),
                )
                .child(div().text_color(muted).child(format!("{lines}{removed}")))
                .child(
                    Button::new(("pr-guide-open", ix))
                        .ghost()
                        .xsmall()
                        .label("Open in Code")
                        .on_click(cx.listener(move |this, _, _, cx| this.open_in_code(&path, cx))),
                );
            let cut = self.guide.excerpts.get(ix).cloned().flatten();
            let here = !placed
                && cut.as_ref().is_some_and(|(state, _)| {
                    boxed.as_ref().is_some_and(|at| state.read(cx).has_line(at))
                });
            placed |= here;
            let mine: Vec<_> = drafts
                .iter()
                .filter(|draft| {
                    cut.as_ref().is_some_and(|(state, _)| {
                        let line = at(&draft.path, draft.old_side, draft.line);
                        state.read(cx).has_line(&line)
                    })
                })
                .collect();
            let kept: Vec<_> = mine
                .into_iter()
                .map(|draft| self.draft_card(number, draft, cx))
                .collect();
            let body = self.render_cut(cut.as_ref(), writable, None, window, cx);
            out.push(
                v_flex()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_hidden()
                    .child(header)
                    .when(!excerpt.caption.is_empty(), |this| {
                        this.child(
                            div()
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(muted)
                                .child(excerpt.caption.clone()),
                        )
                    })
                    .child(body)
                    .children(kept)
                    .when(here, |this| {
                        this.child(self.line_box_card(number, false, cx))
                    })
                    .into_any_element(),
            );
        }
        // Text typed on another stop or tab is never out of reach.
        if boxed.is_some() && !placed {
            out.push(self.line_box_card(number, true, cx));
        }
        out
    }

    /// One diff at the height of its rows, at most `max`.
    fn render_cut(
        &mut self,
        cut: Option<&Cut>,
        writable: bool,
        max: Option<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let note = |text: &'static str| {
            div()
                .px_2()
                .py_2()
                .text_xs()
                .text_color(muted)
                .child(text)
                .into_any_element()
        };
        let Some((state, rows)) = cut else {
            return note("Loading the diff...");
        };
        if *rows == 0 {
            return note("This file is not in the loaded diff.");
        }
        let row = window.rem_size() * (f32::from(cx.theme().mono_font_size) / 16.) * 1.6;
        // One of the rows is the hunk's header, drawn as a thin line.
        let full = row * (rows.saturating_sub(1) as f32) + px(12.);
        let height = max.map_or(full, |max| full.min(max));
        let mut view = Diff::new(state)
            .line_number(true)
            .header_visible(false)
            .hunk_separator(DiffHunkSeparator::Simple);
        if writable {
            let owner = cx.entity().downgrade();
            view = view.on_add_annotation(move |range, window, cx| {
                let range = range.clone();
                let _ = owner.update(cx, |this, cx| this.open_line_box(range, window, cx));
            });
        }
        div().h(height).child(view).into_any_element()
    }

    /// The files of the stop that none of its excerpts shows.
    fn render_stop_files(
        &mut self,
        stop: &GuideStop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let shown: HashSet<&str> = stop.excerpts.iter().map(|e| e.path.as_str()).collect();
        let others: Vec<_> = stop
            .files
            .iter()
            .filter(|file| !shown.contains(file.path.as_str()))
            .collect();
        if others.is_empty() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let palette = theme::palette(cx);
        let title = if stop.excerpts.is_empty() {
            "Files in this stop"
        } else {
            "Also in this stop"
        };
        let mut list = v_flex()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden();
        for (ix, file) in others.into_iter().enumerate() {
            let open = self.guide.files.get(&file.path).cloned();
            let change = self
                .code
                .shown
                .files
                .iter()
                .find(|change| change.path == file.path);
            let large =
                change.is_some_and(|c| c.additions.saturating_add(c.deletions) > LARGE_FILE);
            let path = file.path.clone();
            let row = h_flex()
                .id(("pr-guide-file", ix))
                .gap_2()
                .px_2()
                .py_1()
                .text_xs()
                .cursor_pointer()
                .hover(|this| this.bg(cx.theme().accent))
                .role(gpui_kit::Role::Button)
                .aria_label(if large {
                    format!("Open {} on the Code tab", file.path)
                } else {
                    format!("Show the diff of {}", file.path)
                })
                .when(ix > 0, |this| {
                    this.border_t_1().border_color(cx.theme().border)
                })
                .child(
                    Icon::new(chevron(open.is_some()))
                        .size_3()
                        .text_color(muted),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(file.path.clone()),
                )
                .children(change.map(|change| {
                    h_flex()
                        .gap_1()
                        .flex_none()
                        .child(
                            div()
                                .text_color(palette.added)
                                .child(format!("+{}", change.additions)),
                        )
                        .child(
                            div()
                                .text_color(cx.theme().danger)
                                .child(format!("-{}", change.deletions)),
                        )
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(muted)
                        .child(file.note.clone()),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if large {
                        this.open_in_code(&path, cx);
                    } else {
                        this.toggle_guide_file(&path, cx);
                    }
                }));
            list = list.child(row);
            if let Some(cut) = open {
                let max = Some(px(FILE_MAX_H));
                list = list.child(self.render_cut(cut.as_ref(), false, max, window, cx));
            }
        }
        Some(
            v_flex()
                .gap_1p5()
                .child(div().text_xs().text_color(muted).child(title))
                .child(list)
                .into_any_element(),
        )
    }
}

fn chevron(open: bool) -> IconName {
    if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    }
}

/// A diff of its own for what [`cut`] found; no rows when it found nothing.
fn diff_state(found: Option<(DiffFile, usize)>, cx: &mut App) -> Cut {
    let (files, rows) = match found {
        Some((file, rows)) => (vec![file], rows),
        None => (Vec::new(), 0),
    };
    let state = cx.new(|cx| DiffState::new(files, cx).with_mode(DiffMode::Unified));
    (state, rows)
}
