//! "Search community themes" in "Add a theme", as T3 Code's
//! `ThemeSearchSection` searches Open VSX. Nothing is asked before the user
//! searches, and closing the panel drops what is in flight.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IndexPath, Sizable as _, StyledExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, Image, ImageFormat, IntoElement as _,
    ParentElement as _, SharedString, Styled as _, StyledImage as _, Subscription, Task, Window,
    div, img, prelude::FluentBuilder as _, px,
};
use perihelion_engine::{ThemeExtension, ThemeRegistry, ThemeSort};

use super::{Look, SettingsView};
use crate::motion::Button;

const SUGGESTED: [&str; 4] = ["Dracula", "Catppuccin", "Nord", "Tokyo Night"];
const DEBOUNCE: Duration = Duration::from_millis(350);
/// The least width of a result card.
const CARD_W: gpui_kit::Pixels = px(260.);
/// The largest icon read, in pixels on a side.
const ICON_MAX_SIDE: u32 = 2048;
/// The side it is drawn at: the card's 40px on a screen of scale 2.
const ICON_SIDE: u32 = 80;

struct Found {
    extension: ThemeExtension,
    icon: Option<Arc<Image>>,
}

/// Ends the requests made with its flag when a newer one takes its place or the
/// panel closes.
#[derive(Default)]
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The search of one opening of "Add a theme".
pub(super) struct ThemeSearch {
    pub(super) registry: ThemeRegistry,
    pub(super) input: Entity<InputState>,
    sort: ThemeSort,
    sort_select: Entity<SelectState<Vec<SharedString>>>,
    query: String,
    /// `None` until a search has answered.
    results: Option<Vec<Found>>,
    /// Why the last search or install failed, and whether searching again helps.
    error: Option<(SharedString, bool)>,
    searching: bool,
    /// The extension being installed.
    installing: Option<String>,
    task: Task<()>,
    stop: Stop,
    _subscriptions: [Subscription; 2],
}

/// The icon as one small still picture. The bytes are untrusted, and GPUI
/// unpacks every frame of an animation at the size of the whole picture, so it
/// is given a PNG of the first frame only. SVG is not read.
///
/// Unpacks a picture: not for the UI thread.
fn icon_of(bytes: &[u8]) -> Option<Arc<Image>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    use image::ImageFormat::{Gif, Jpeg, Png, WebP};
    if !matches!(reader.format(), Some(Png | Jpeg | WebP | Gif)) {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(ICON_MAX_SIDE);
    limits.max_image_height = Some(ICON_MAX_SIDE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let picture = reader.decode().ok()?;
    if picture.width() == 0 || picture.height() == 0 {
        return None;
    }
    let still = picture.resize_to_fill(ICON_SIDE, ICON_SIDE, image::imageops::FilterType::Triangle);
    let mut png = Vec::new();
    still
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
}

/// 1234 as "1.2K", as `Intl.NumberFormat`'s compact notation writes it.
fn compact(n: u64) -> String {
    const UNITS: [&str; 4] = ["", "K", "M", "B"];
    let (mut value, mut unit) = (n as f64, 0);
    while unit + 1 < UNITS.len() && (value * 10.).round() / 10. >= 1000. {
        value /= 1000.;
        unit += 1;
    }
    format!("{}{}", (value * 10.).round() / 10., UNITS[unit])
}

impl ThemeSearch {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search themes..."));
        let labels: Vec<SharedString> = ThemeSort::ALL.iter().map(|s| s.label().into()).collect();
        let sort_select =
            cx.new(|cx| SelectState::new(labels, Some(IndexPath::default()), window, cx));
        let typed = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Change => this.theme_query_changed(window, cx),
            InputEvent::PressEnter { .. } => this.search_themes(Duration::ZERO, window, cx),
            _ => {}
        });
        let sorted = cx.subscribe_in(
            &sort_select,
            window,
            |this, _, event: &SelectEvent<Vec<SharedString>>, window, cx| {
                let SelectEvent::Confirm(Some(label)) = event else {
                    return;
                };
                let sort = ThemeSort::ALL
                    .into_iter()
                    .find(|sort| sort.label() == label.as_ref());
                if let (Some(sort), Some(search)) = (sort, this.appearance.search.as_mut())
                    && search.sort != sort
                {
                    search.sort = sort;
                    this.search_themes(Duration::ZERO, window, cx);
                }
            },
        );
        input.update(cx, |input, cx| input.focus(window, cx));
        Self {
            registry: ThemeRegistry::default(),
            input,
            sort: ThemeSort::default(),
            sort_select,
            query: String::new(),
            results: None,
            error: None,
            searching: false,
            installing: None,
            task: Task::ready(()),
            stop: Stop::default(),
            _subscriptions: [typed, sorted],
        }
    }
}

impl SettingsView {
    fn theme_query_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(search) = &mut self.appearance.search else {
            return;
        };
        // Words typed during an install are searched when it ends.
        if search.installing.is_some() {
            return;
        }
        let query = search.input.read(cx).value().trim().to_owned();
        if query != search.query {
            search.query = query;
            self.search_themes(DEBOUNCE, window, cx);
        }
    }

    /// Asks for the words in the field after `delay`, in place of any search on
    /// its way.
    fn search_themes(&mut self, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        let Some(search) = &mut self.appearance.search else {
            return;
        };
        if search.installing.is_some() {
            return;
        }
        search.query = search.input.read(cx).value().trim().to_owned();
        search.error = None;
        search.stop = Stop::default();
        if search.query.is_empty() {
            search.results = None;
            search.searching = false;
            search.task = Task::ready(());
            return cx.notify();
        }
        search.searching = true;
        let registry = search.registry.cancelled_by(search.stop.0.clone());
        let (query, sort) = (search.query.clone(), search.sort);
        search.task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let answer = cx
                .background_spawn(async move {
                    let found = registry.search(&query, sort)?;
                    let found = found.into_iter().map(|extension| Found {
                        icon: extension.icon.as_deref().and_then(icon_of),
                        extension,
                    });
                    Ok::<Vec<Found>, String>(found.collect())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(search) = &mut this.appearance.search else {
                    return;
                };
                search.searching = false;
                match answer {
                    Ok(found) => search.results = Some(found),
                    Err(error) => {
                        search.results = None;
                        search.error = Some((error.into(), true));
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Installs, or asks first when it would replace the themes installed before.
    fn choose_extension(
        &mut self,
        extension: ThemeExtension,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.installed(&extension) {
            return self.install_extension(extension, window, cx);
        }
        let title = format!("Update “{}”?", extension.name);
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (owner, extension) = (owner.clone(), extension.clone());
            alert
                .title(title.clone())
                .description(
                    "This replaces its installed variants, including any local edits. Variants \
                     no longer in the extension will be removed.",
                )
                .confirm()
                .ok_text("Update theme")
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.install_extension(extension.clone(), window, cx)
                    });
                    true
                })
        });
    }

    fn installed(&self, extension: &ThemeExtension) -> bool {
        let collection = Some(extension.collection());
        self.appearance
            .themes
            .iter()
            .any(|theme| theme.collection == collection)
    }

    fn install_extension(
        &mut self,
        extension: ThemeExtension,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let updated = self.installed(&extension);
        // As they are now; a change during the download is not written over.
        let collection = extension.collection();
        let mut expected = self.engine.custom_themes().unwrap_or_default();
        expected.retain(|theme| theme.collection.as_ref() == Some(&collection));
        let Some(search) = &mut self.appearance.search else {
            return;
        };
        search.installing = Some(extension.id.clone());
        search.error = None;
        // The search on its way is dropped, so its words are still to be asked.
        if search.searching {
            search.query.clear();
        }
        search.searching = false;
        search.task = Task::ready(());
        search.stop = Stop::default();
        let registry = search.registry.cancelled_by(search.stop.0.clone());
        let session = search.input.entity_id();
        cx.spawn_in(window, async move |this, cx| {
            let themes = cx
                .background_spawn(async move { registry.download(&extension) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Closing the panel cancels the install.
                let Some(search) = this
                    .appearance
                    .search
                    .as_mut()
                    .filter(|search| search.input.entity_id() == session)
                else {
                    return;
                };
                search.installing = None;
                let installed = themes.and_then(|themes| {
                    this.engine
                        .install_theme_collection(&collection, themes.clone(), &expected)
                        .map(|()| themes)
                        .map_err(|error| error.to_string())
                });
                match installed {
                    Ok(themes) => this.themes_installed(&themes, updated, window, cx),
                    Err(error) => {
                        if search.input.read(cx).value().trim() != search.query {
                            this.search_themes(Duration::ZERO, window, cx);
                        }
                        if let Some(search) = &mut this.appearance.search {
                            search.error = Some((error.into(), false));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn themes_installed(
        &mut self,
        themes: &[perihelion_engine::CustomTheme],
        updated: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.appearance.themes = self.engine.custom_themes().unwrap_or_default();
        let verb = if updated { "updated" } else { "added" };
        let status = match themes {
            [theme] => format!("{} {verb}.", theme.name),
            _ => {
                let names: Vec<&str> = themes.iter().map(|t| t.name.as_str()).collect();
                format!("{} themes {verb}: {}.", themes.len(), names.join(", "))
            }
        };
        self.status = Some(status.into());
        self.appearance.import = None;
        self.appearance.search = None;
        self.apply_themes(window, cx);
    }

    pub(super) fn render_theme_search(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let search = self.appearance.search.as_ref()?;
        let muted = look.muted;
        let installing = search.installing.is_some();
        let note = |text: &'static str| div().text_xs().text_color(muted).child(text);

        let suggestions = SUGGESTED.iter().map(|&suggestion| {
            Button::new(SharedString::from(format!("theme-suggest-{suggestion}")))
                .ghost()
                .xsmall()
                .label(suggestion)
                .disabled(installing)
                .on_click(cx.listener(move |this, _, window, cx| {
                    let Some(search) = &this.appearance.search else {
                        return;
                    };
                    let input = search.input.clone();
                    input.update(cx, |input, cx| input.set_value(suggestion, window, cx));
                    this.search_themes(Duration::ZERO, window, cx);
                }))
        });
        let any = search.results.as_ref().is_some_and(|r| !r.is_empty());
        let popular = h_flex()
            .justify_between()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .flex_wrap()
                    .child(note("Popular"))
                    .children(suggestions),
            )
            .when(any, |row| {
                row.child(
                    h_flex().gap_2().items_center().child(note("Sort")).child(
                        div().w(px(170.)).child(
                            Select::new(&search.sort_select)
                                .accessibility_label("Sort themes")
                                .disabled(installing)
                                .small(),
                        ),
                    ),
                )
            });

        let error = search.error.as_ref().map(|(error, retry)| {
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(error.clone()),
                )
                .when(*retry, |row| {
                    row.child(
                        Button::new("theme-search-retry")
                            .outline()
                            .xsmall()
                            .label("Retry")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.search_themes(Duration::ZERO, window, cx)
                            })),
                    )
                })
        });

        let results = search.results.as_ref().map(|results| {
            if results.is_empty() {
                return v_flex()
                    .py_8()
                    .items_center()
                    .rounded(look.radius)
                    .border_1()
                    .border_dashed()
                    .border_color(look.border)
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child("No supported open-source themes found"),
                    )
                    .child(note("Try a broader search."))
                    .into_any_element();
            }
            let cards: Vec<AnyElement> = results
                .iter()
                .map(|found| self.render_extension(found, search, look, cx))
                .collect();
            h_flex()
                .gap_2()
                .flex_wrap()
                .items_stretch()
                .children(cards)
                // Keeps a lone card of the last row as wide as the others.
                .children((0..2).map(|_| div().flex_1().min_w(CARD_W)))
                .into_any_element()
        });

        Some(
            v_flex()
                .gap_3()
                .child(
                    v_flex()
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .child("Search community themes"),
                        )
                        .child(note("Find open-source themes from Open VSX. Only your search words are sent.")),
                )
                .child(
                    Input::new(&search.input)
                        .aria_label("Search Open VSX themes")
                        .cleanable(true)
                        .prefix(match search.searching {
                            true => Spinner::new().small().into_any_element(),
                            false => Icon::new(IconName::Search)
                                .small()
                                .text_color(muted)
                                .into_any_element(),
                        }),
                )
                .when(!search.searching || search.results.is_some(), |this| {
                    this.child(popular)
                })
                .children(error)
                .when(search.searching && search.results.is_none(), |this| {
                    this.child(
                        h_flex()
                            .py_6()
                            .gap_2()
                            .justify_center()
                            .items_center()
                            .child(Spinner::new().small())
                            .child(note("Searching themes...")),
                    )
                })
                .children(results)
                .into_any_element(),
        )
    }

    fn render_extension(
        &self,
        found: &Found,
        search: &ThemeSearch,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let extension = &found.extension;
        let installed = self.installed(extension);
        let busy = search.installing.as_deref() == Some(extension.id.as_str());
        let name = extension.name.clone();
        let (label, saying) = match (installed, busy) {
            (false, false) => ("Install", "Install"),
            (false, true) => ("Installing...", "Installing"),
            (true, false) => ("Update", "Update"),
            (true, true) => ("Updating...", "Updating"),
        };
        let downloads = match extension.downloads {
            1 => "1 download".to_owned(),
            n => format!("{} downloads", compact(n)),
        };
        let description = match extension.description.trim() {
            "" => "A community color theme for your editor.".to_owned(),
            text => text.chars().take(240).collect(),
        };
        let icon = match &found.icon {
            Some(icon) => img(icon.clone())
                .size_full()
                .object_fit(gpui_kit::ObjectFit::Cover)
                .into_any_element(),
            None => Icon::new(IconName::Palette)
                .small()
                .text_color(look.muted)
                .into_any_element(),
        };
        let source = extension.source_url.clone().map(|url| {
            Button::new(SharedString::from(format!("theme-source-{}", extension.id)))
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::ExternalLink))
                .tooltip(url.clone())
                .accessibility_label(format!("View source for {name}"))
                .on_click(move |_, _, cx| cx.open_url(&url))
        });
        let install = {
            let extension = extension.clone();
            Button::new(SharedString::from(format!(
                "theme-install-{}",
                extension.id
            )))
            .outline()
            .xsmall()
            .icon(Icon::new(if installed {
                IconName::RefreshCw
            } else {
                IconName::Package
            }))
            .label(label)
            .loading(busy)
            .disabled(search.installing.is_some())
            .accessibility_label(format!("{saying} {name}"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.choose_extension(extension.clone(), window, cx)
            }))
        };
        v_flex()
            .flex_1()
            .min_w(CARD_W)
            .p_3()
            .gap_2()
            .rounded(look.radius)
            .border_1()
            .border_color(look.border)
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .size_10()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .rounded(look.radius)
                            .bg(look.active)
                            .child(icon),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(div().text_sm().font_medium().truncate().child(name))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(look.muted)
                                    .truncate()
                                    .child(format!("{} · {downloads}", extension.publisher)),
                            ),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(look.muted)
                    .line_clamp(2)
                    .child(description),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().children(source))
                    .child(install),
            )
            .into_any_element()
    }
}

#[cfg(test)]
#[path = "theme_search_tests.rs"]
mod tests;
