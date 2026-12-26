//! The "Artifacts" tab: reports the pull request's runs left on GitHub.
//!
//! Their text is written by the pull request's code. An HTML one is shown as its source, or
//! as native text blocks: no script, style or address of it ever reaches a renderer.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _,
    button::ButtonVariants as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Task, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_git::{ArtifactContent, PrArtifact, PrArtifacts, PrDetail};

use super::{DetailTab, Load, PrView, error_text, open_link};
use crate::motion::Button;
use crate::preview_view::offline_html;
use crate::theme;

/// How much of an HTML artifact's source is drawn.
const SOURCE_CHARS: usize = 32_000;

#[derive(Default)]
pub(super) struct Artifacts {
    /// The pull request's address and head these are of.
    of: (String, String),
    pub(super) page: u32,
    pub(super) read: Rc<PrArtifacts>,
    error: Option<SharedString>,
    open: Option<u64>,
    /// The open artifact drawn, once the reader asked for it.
    pub(super) preview: Option<offline_html::Html>,
    /// Works out `preview`; dropped with what it is of.
    drawing: Option<Task<()>>,
    task: Option<Task<()>>,
}

impl Artifacts {
    fn show_source(&mut self) {
        (self.preview, self.drawing) = (None, None);
    }
}

impl PrView {
    /// The artifacts read for `detail`, when there is a tab of them to show.
    pub(super) fn artifacts_of(&self, detail: &PrDetail) -> Option<&Artifacts> {
        let held = &self.artifacts;
        (held.of.0 == detail.info.url
            && held.of.1 == detail.info.head_sha
            && (!held.read.items.is_empty() || held.page > 1))
            .then_some(held)
    }

    /// Reads page `page` of the artifacts of the pull request on screen.
    pub(super) fn load_artifacts(&mut self, page: u32, cx: &mut Context<Self>) {
        let Load::Ready(detail) = &self.detail else {
            return;
        };
        if !perihelion_git::host_caps(detail.repository.host).artifacts {
            return;
        }
        let of = (detail.info.url.clone(), detail.info.head_sha.clone());
        let (repository, number) = (detail.repository.clone(), detail.info.number);
        if self.artifacts.of != of {
            self.artifacts = Artifacts {
                of,
                page: 1,
                ..Artifacts::default()
            };
        }
        let page = page.max(1);
        let head = self.artifacts.of.1.clone();
        let dir = self.worktree.clone();
        self.artifacts.task = Some(cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    perihelion_git::pr_artifacts(&dir, &repository, number, &head, page)
                        .map_err(error_text)
                })
                .await;
            let _ = this.update(cx, |this, cx| this.show_artifacts(page, read, cx));
        }));
    }

    pub(super) fn show_artifacts(
        &mut self,
        page: u32,
        read: Result<PrArtifacts, String>,
        cx: &mut Context<Self>,
    ) {
        let held = &mut self.artifacts;
        match read {
            Ok(read) => {
                if held.page != page {
                    held.open = None;
                    held.show_source();
                }
                (held.page, held.read, held.error) = (page, Rc::new(read), None);
            }
            // The page on screen stays; a first read that failed leaves no tab.
            Err(error) => {
                log::warn!("could not read the pull request's artifacts: {error}");
                held.error = Some(format!("Could not load artifacts. {error}").into());
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_artifact(&mut self, number: u64, cx: &mut Context<Self>) {
        let held = &mut self.artifacts;
        held.open = (held.open != Some(number)).then_some(number);
        held.show_source();
        cx.notify();
    }

    /// Draws the open artifact, away from the UI thread: its text can be made to take seconds.
    fn draw_artifact(&mut self, cx: &mut Context<Self>) {
        let held = &mut self.artifacts;
        let open = held.read.items.iter().find(|x| Some(x.number) == held.open);
        let Some(ArtifactContent::Html(source)) = open.map(|item| &item.content) else {
            return;
        };
        let source = source.clone();
        held.drawing = Some(cx.spawn(async move |this, cx| {
            let drawn = cx
                .background_spawn(async move { offline_html::parse(&source, false) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.artifacts.preview = Some(drawn);
                this.artifacts.drawing = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn render_artifacts(
        &mut self,
        detail: &PrDetail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        debug_assert_eq!(self.reading.tab, DetailTab::Artifacts);
        let muted = cx.theme().muted_foreground;
        let Some(held) = self.artifacts_of(detail) else {
            return div()
                .p_4()
                .text_sm()
                .text_color(muted)
                .child("No artifacts for this revision")
                .into_any_element();
        };
        let (page, has_next, error) = (held.page, held.read.has_next, held.error.clone());
        let read = held.read.clone();
        let rows: Vec<AnyElement> = (read.items.iter())
            .map(|item| self.artifact_row(detail, item, cx))
            .collect();
        v_flex()
            .px_4()
            .py_2()
            .gap_2()
            .min_w_0()
            .children(error.map(|error| div().text_sm().text_color(cx.theme().danger).child(error)))
            .children(rows)
            .when(page > 1 || has_next, |this| {
                this.child(
                    h_flex()
                        .justify_between()
                        .child(
                            Button::new("pr-artifacts-previous")
                                .outline()
                                .xsmall()
                                .label("Previous")
                                .disabled(page <= 1)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.load_artifacts(page - 1, cx)
                                })),
                        )
                        .child(
                            Button::new("pr-artifacts-next")
                                .outline()
                                .xsmall()
                                .label("Next")
                                .disabled(!has_next)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.load_artifacts(page + 1, cx)
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    fn artifact_row(
        &mut self,
        detail: &PrDetail,
        item: &PrArtifact,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = item.number;
        let url = format!("{}/artifacts/{number}", detail.info.url);
        let expandable = item.content != ArtifactContent::External;
        let open = expandable && self.artifacts.open == Some(number);
        let mut about = Vec::new();
        if !item.author.is_empty() {
            about.push(format!("@{}", item.author));
        }
        if !item.commit.is_empty() {
            about.push(item.commit.chars().take(7).collect());
        }
        let about = about.join(" \u{b7} ");
        let row = Button::new(SharedString::from(format!("pr-artifact-{number}")))
            .ghost()
            .small()
            .w_full()
            .justify_start()
            .icon(match (&item.content, open) {
                (ArtifactContent::External, _) => IconName::ExternalLink,
                (_, true) => IconName::ChevronDown,
                (_, false) => IconName::ChevronRight,
            })
            .accessibility_label(format!("{} {about}", item.name))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_medium()
                            .child(item.name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(about),
                    ),
            );
        let row = if expandable {
            row.on_click(cx.listener(move |this, _, _, cx| this.toggle_artifact(number, cx)))
        } else {
            let url = url.clone();
            row.on_click(move |_, _, cx| open_link(&url, cx))
        };
        let column = v_flex().min_w_0().gap_1().child(row);
        if !open {
            return column.into_any_element();
        }
        let content = match &item.content {
            ArtifactContent::Markdown(text) => div()
                .text_sm()
                .child(self.markdown(format!("artifact:{number}"), text, cx))
                .into_any_element(),
            ArtifactContent::Html(source) => self.artifact_html(source, cx),
            ArtifactContent::External => return column.into_any_element(),
        };
        column
            .child(content)
            .child(
                h_flex().child(
                    Button::new(SharedString::from(format!("pr-artifact-open-{number}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ExternalLink)
                        .label("Open on GitHub")
                        .on_click(move |_, _, cx| open_link(&url, cx)),
                ),
            )
            .into_any_element()
    }

    /// The source of an HTML artifact, or the reader's drawing of it.
    fn artifact_html(&mut self, source: &str, cx: &mut Context<Self>) -> AnyElement {
        let drawing = self.artifacts.drawing.is_some();
        let drawn = drawing || self.artifacts.preview.is_some();
        let toggle = |id: &'static str, label: &'static str, on: bool| {
            Button::new(id).ghost().xsmall().label(label).selected(on)
        };
        let bar = h_flex()
            .gap_1()
            .child(
                toggle("pr-artifact-source", "Source", !drawn).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.artifacts.show_source();
                        cx.notify();
                    },
                )),
            )
            .child(
                toggle("pr-artifact-preview", "Preview", drawn)
                    .loading(drawing)
                    .on_click(cx.listener(|this, _, _, cx| this.draw_artifact(cx))),
            );
        let body = match &self.artifacts.preview {
            // It says itself what does not run.
            Some(html) => html.render(theme::palette(cx), cx),
            None => {
                let shown: String = source.chars().take(SOURCE_CHARS).collect();
                let cut = shown.len() < source.len();
                v_flex()
                    .id("pr-artifact-text")
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .p_2()
                    .rounded(px(6.))
                    .bg(theme::palette(cx).inset)
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .child(shown)
                    .when(cut, |this| this.child("\u{2026}"))
                    .into_any_element()
            }
        };
        v_flex()
            .min_w_0()
            .gap_2()
            .child(bar)
            .child(body)
            .into_any_element()
    }
}
