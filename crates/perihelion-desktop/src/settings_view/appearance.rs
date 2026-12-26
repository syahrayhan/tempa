//! Settings → Appearance: the mode, the themes and their editor, theme files,
//! fonts and the background image.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IndexPath, Sizable as _, StyledExt as _, ThemeMode,
    button::{ButtonVariant, ButtonVariants as _},
    color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState},
    h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    searchable_list::SearchableVec,
    select::{Select, SelectEvent, SelectState},
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Global, Hsla, IntoElement as _,
    ParentElement as _, PathPromptOptions, Rgba, SharedString, Styled as _, Subscription, Task,
    Window, div, prelude::FluentBuilder as _, px, relative,
};
use perihelion_engine::{
    AppSettings, ChatWidth, CustomTheme, Engine, HtmlPreviewWidth, ThemeColors,
    default_theme_colors, normalize_color, parse_theme_import, read_theme_file, theme_id_from_name,
    unique_theme_name, update_theme_color, vivid_theme_colors,
};

use super::theme_search::ThemeSearch;
use super::theme_usage;
use super::{
    Group, Look, Sections, SettingsView, card, managed_block, managed_note, new_input, read_text,
    section_with_action, setting_row,
};
use crate::attachment_preview;
use crate::motion::Button;
use crate::theme::{self, CUSTOM_PREFIX, Preview, ThemePreset};

const FONT_SIZES: [(&str, u16); 13] = [
    ("8 px", 8),
    ("9 px", 9),
    ("10 px", 10),
    ("11 px", 11),
    ("12 px", 12),
    ("13 px", 13),
    ("14 px", 14),
    ("15 px", 15),
    ("16 px", 16),
    ("17 px", 17),
    ("18 px", 18),
    ("19 px", 19),
    ("20 px", 20),
];

/// The frame of a font sample.
fn sample_box(cx: &App) -> gpui_kit::Div {
    div()
        .px_3()
        .py_2()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
}

fn code_sample(cx: &App) -> AnyElement {
    let palette = theme::palette(cx);
    let line = |color: gpui_kit::Hsla, text: &'static str| div().text_color(color).child(text);
    sample_box(cx)
        .bg(palette.inset)
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(cx.theme().mono_font_size)
        .child("  pub fn label(user: &User) -> String {")
        .child(line(palette.removed, "-     user.name.to_uppercase()"))
        .child(line(
            palette.added,
            "+     format!(\"{} <{}>\", user.name, user.email) // 0O 1lI",
        ))
        .child("  }")
        .into_any_element()
}

fn terminal_sample(cx: &App) -> AnyElement {
    let palette = theme::palette(cx);
    sample_box(cx)
        .bg(palette.terminal)
        .text_color(palette.terminal_foreground)
        .font_family(theme::terminal_font(cx))
        .text_size(theme::terminal_font_size(cx))
        .child("$ cargo test")
        .child(
            div()
                .text_color(palette.added)
                .child("test result: ok. 85 passed; 0 failed"),
        )
        .child("$ 0O 1lI |{}[]")
        .into_any_element()
}

/// The editor's colours, grouped as T3 Code groups them. Picking one recolours
/// the roles that follow it (`update_theme_color`).
const FAMILIES: [(&str, &[(&str, &str)]); 5] = [
    (
        "Foundation",
        &[
            ("Background", "canvas"),
            ("Surface", "surface"),
            ("Raised surface", "surfaceRaised"),
            ("Overlay", "surfaceOverlay"),
            ("Text", "text"),
            ("Muted text", "mutedForeground"),
            ("Border", "border"),
            ("Input", "input"),
        ],
    ),
    (
        "Brand & content",
        &[
            ("Subtle surface", "secondary"),
            ("Highlight surface", "accentSurface"),
            ("Accent", "accent"),
            ("Action", "messageAction"),
            ("Message surface", "messageSurface"),
            ("Code surface", "codeBackground"),
        ],
    ),
    (
        "Search",
        &[
            ("Search matches", "searchMatchBackground"),
            ("Current match", "searchMatchActiveBackground"),
        ],
    ),
    (
        "Context",
        &[
            ("Sidebar background", "sidebar"),
            ("Sidebar controls", "sidebarControlSurface"),
            ("Sidebar selection", "sidebarRowSelected"),
            ("Terminal background", "terminalBackground"),
        ],
    ),
    (
        "Status",
        &[
            ("Error", "error"),
            ("Warning", "warning"),
            ("Added lines", "diffAdded"),
            ("Removed lines", "diffRemoved"),
            ("File icons", "fileIcon"),
        ],
    ),
];

/// The simple editor's two colours; the rest follow them.
const SIMPLE_ROLES: [(&str, &str); 2] = [("Background", "canvas"), ("Accent", "accent")];

const DEFAULT_FONT: &str = "Default";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontSlot {
    Interface,
    Prompt,
    Code,
    Terminal,
}

impl FontSlot {
    const ALL: [Self; 4] = [Self::Interface, Self::Prompt, Self::Code, Self::Terminal];

    fn label(self) -> &'static str {
        match self {
            Self::Interface => "Interface font",
            Self::Prompt => "Prompt font",
            Self::Code => "Code font",
            Self::Terminal => "Terminal font",
        }
    }

    fn family(self, settings: &AppSettings) -> &String {
        match self {
            Self::Interface => &settings.ui_font,
            Self::Prompt => &settings.prompt_font,
            Self::Code => &settings.code_font,
            Self::Terminal => &settings.terminal_font,
        }
    }

    fn set(self, settings: &mut AppSettings, family: String) {
        *match self {
            Self::Interface => &mut settings.ui_font,
            Self::Prompt => &mut settings.prompt_font,
            Self::Code => &mut settings.code_font,
            Self::Terminal => &mut settings.terminal_font,
        } = family;
    }
}

type FontSelect = Entity<SelectState<SearchableVec<SharedString>>>;

/// A theme editor left unsaved when Settings closed, for the next
/// Settings > Appearance.
#[derive(Default)]
struct ParkedEditor(Option<Draft>);

impl Global for ParkedEditor {}

/// What the editor holds that is not a widget.
struct Draft {
    saved_id: Option<String>,
    theme: CustomTheme,
    dark: bool,
    advanced: bool,
    name: String,
}

/// What the Appearance tab keeps between frames.
pub(super) struct AppearancePanel {
    pub(super) themes: Vec<CustomTheme>,
    pub(super) editor: Option<Editor>,
    /// The pasted theme; present while "Add theme" is open.
    pub(super) import: Option<Entity<TextareaState>>,
    /// The Open VSX search beside it.
    pub(super) search: Option<ThemeSearch>,
    error: Option<SharedString>,
    fonts: Vec<(FontSlot, FontSelect)>,
    _font_subscriptions: Vec<Subscription>,
    /// Counts the picks and removals of a background: only the latest is kept.
    background_change: u64,
    /// The work of the latest one. Each waits for the one before, so that no
    /// cleanup runs beside a copy.
    background_task: Task<()>,
}

impl AppearancePanel {
    pub(super) fn new(
        engine: &Engine,
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Self {
        let mut families: Vec<SharedString> = cx
            .text_system()
            .all_font_names()
            .into_iter()
            // Hidden system families start with a dot.
            .filter(|name| !name.starts_with('.'))
            .map(SharedString::from)
            .collect();
        families.sort();
        families.dedup();
        families.insert(0, DEFAULT_FONT.into());
        let mut fonts = Vec::new();
        let mut subscriptions = Vec::new();
        for slot in FontSlot::ALL {
            let chosen = slot.family(settings);
            let row = families
                .iter()
                .position(|family| family.as_ref() == chosen)
                .unwrap_or(0);
            let select = cx.new(|cx| {
                SelectState::new(
                    SearchableVec::new(families.clone()),
                    Some(IndexPath::default().row(row)),
                    window,
                    cx,
                )
                .searchable(true)
            });
            subscriptions.push(cx.subscribe_in(
                &select,
                window,
                move |this, _, event: &SelectEvent<SearchableVec<SharedString>>, _, cx| {
                    let SelectEvent::Confirm(Some(family)) = event else {
                        return;
                    };
                    let family = match family.as_ref() {
                        DEFAULT_FONT => String::new(),
                        family => family.to_owned(),
                    };
                    this.set(cx, |s| slot.set(s, family));
                    theme::apply_fonts(&this.settings, cx);
                },
            ));
            fonts.push((slot, select));
        }
        // Covers closing the window and replacing this view.
        cx.on_release(|this, cx| this.park_theme_editor(cx))
            .detach();
        Self {
            themes: engine.custom_themes().unwrap_or_default(),
            editor: None,
            import: None,
            search: None,
            error: None,
            fonts,
            _font_subscriptions: subscriptions,
            background_change: 0,
            background_task: Task::ready(()),
        }
    }
}

impl AppearancePanel {
    /// Shows the families `settings` name in the font lists.
    pub(super) fn show_fonts(
        &self,
        settings: &AppSettings,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) {
        for (slot, select) in &self.fonts {
            let family = match slot.family(settings).as_str() {
                "" => DEFAULT_FONT.into(),
                family => SharedString::from(family.to_owned()),
            };
            select.update(cx, |select, cx| {
                select.set_selected_value(&family, window, cx)
            });
        }
    }

    /// Whether a pasted theme waits to be added.
    pub(super) fn importing(&self, cx: &App) -> bool {
        self.import
            .as_ref()
            .is_some_and(|text| !text.read(cx).value().trim().is_empty())
    }
}

/// A theme being made or changed; nothing is saved until "Save".
pub(super) struct Editor {
    /// `None` while the theme is new.
    saved_id: Option<String>,
    pub(super) draft: CustomTheme,
    pub(super) dark: bool,
    pub(super) advanced: bool,
    pub(super) name: Entity<InputState>,
    /// The role whose use is shown, and the blinking of it.
    pub(super) shown: Option<(&'static str, Task<()>)>,
    pickers: Vec<(&'static str, Entity<ColorPickerState>)>,
    _subscriptions: Vec<Subscription>,
}

impl Editor {
    fn colors(&self) -> Option<&ThemeColors> {
        self.draft.colors(self.dark)
    }

    fn colors_mut(&mut self) -> &mut Option<ThemeColors> {
        if self.dark {
            &mut self.draft.dark
        } else {
            &mut self.draft.light
        }
    }

    /// The colour a picker shows for `role`.
    fn color(&self, role: &str) -> Hsla {
        let fallback = || {
            default_theme_colors(self.dark).remove(role).or_else(|| {
                // Perihelion's own roles have no T3 default.
                theme::preset_colors(ThemePreset::Perihelion, self.dark).remove(role)
            })
        };
        self.colors()
            .and_then(|colors| colors.get(role).cloned())
            .or_else(fallback)
            .and_then(|value| hsla_of(&value))
            .unwrap_or_else(Hsla::transparent_black)
    }

    fn sync_pickers(&self, window: &mut Window, cx: &mut Context<SettingsView>) {
        for (role, picker) in &self.pickers {
            let color = self.color(role);
            if picker.read(cx).value() != Some(color) {
                picker.update(cx, |state, cx| state.set_value(color, window, cx));
            }
        }
    }
}

/// `#rrggbb[aa]` as a colour.
fn hsla_of(value: &str) -> Option<Hsla> {
    let hex = value.strip_prefix('#')?;
    let n = u32::from_str_radix(hex, 16).ok()?;
    let rgba = match hex.len() {
        6 => (n << 8) | 0xff,
        8 => n,
        _ => return None,
    };
    Some(gpui_kit::rgba(rgba).into())
}

/// A picked colour as the theme stores it.
fn hex_of(color: Hsla) -> Option<String> {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    normalize_color(&format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        byte(c.r),
        byte(c.g),
        byte(c.b),
        byte(c.a)
    ))
}

#[cfg(test)]
impl SettingsView {
    /// Saves as any change on the page does.
    pub(crate) fn save_unchanged(&mut self, cx: &mut Context<Self>) {
        self.save_settings(cx);
    }

    /// Opens Appearance and leaves an edited, unsaved copy of Perihelion on screen.
    pub(crate) fn leave_a_theme_unsaved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select_tab(super::SettingsTab::Appearance, window, cx);
        self.edit_theme("perihelion", true, window, cx);
        let name = self.appearance.editor.as_ref().unwrap().name.clone();
        name.update(cx, |name, cx| name.set_value("Half done", window, cx));
        self.recolor("canvas", hsla_of("#803030").unwrap(), window, cx);
    }

    pub(crate) fn edits_a_theme(&self) -> bool {
        self.appearance.editor.is_some()
    }

    /// Opens Appearance and reads the name in the editor, if it is open.
    pub(crate) fn theme_in_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.select_tab(super::SettingsTab::Appearance, window, cx);
        let editor = self.appearance.editor.as_ref()?;
        Some(editor.name.read(cx).value().to_string())
    }
}

/// A theme as the picker lists it.
struct Listed {
    id: String,
    name: SharedString,
}

fn listed_themes(custom: &[CustomTheme]) -> Vec<Listed> {
    let presets = ThemePreset::all().iter().map(|preset| Listed {
        id: preset.id().to_owned(),
        name: preset.label().into(),
    });
    let own = custom.iter().map(|theme| Listed {
        id: format!("{CUSTOM_PREFIX}{}", theme.id),
        name: theme.name.clone().into(),
    });
    presets.chain(own).collect()
}

/// The least width of a theme card.
const CARD_W: gpui_kit::Pixels = px(240.);

/// A small drawing of the app in a theme's colours.
/// `status` colours two of the right panel's three rows.
fn wireframe(p: Preview, status: [Hsla; 2]) -> AnyElement {
    let line = gpui_kit::hsla(0., 0., 0.5, 0.25);
    let block = |x: f32, y: f32, w: f32, h: f32, color: Hsla| {
        div()
            .absolute()
            .left(relative(x))
            .top(relative(y))
            .w(relative(w))
            .h(relative(h))
            .rounded(px(3.))
            .bg(color)
    };
    div()
        .absolute()
        .size_full()
        .bg(p.canvas)
        .child(
            div()
                .absolute()
                .h_full()
                .w(relative(0.22))
                .bg(p.sidebar)
                .border_r_1()
                .border_color(line),
        )
        .child(block(0.03, 0.08, 0.16, 0.08, p.surface))
        .child(block(0.03, 0.22, 0.16, 0.07, p.accent_surface))
        .child(block(0.03, 0.32, 0.16, 0.07, p.message.opacity(0.7)))
        .child(block(0.03, 0.42, 0.16, 0.07, p.message.opacity(0.5)))
        .child(block(0.48, 0.11, 0.24, 0.09, p.message))
        .child(block(0.27, 0.28, 0.34, 0.05, line))
        .child(block(0.27, 0.38, 0.26, 0.05, line))
        .child(
            block(0.26, 0.77, 0.68, 0.15, p.surface)
                .border_1()
                .border_color(line),
        )
        .child(block(0.27, 0.825, 0.23, 0.04, line).rounded_full())
        .child(block(0.86, 0.81, 0.04, 0.07, p.action).rounded_full())
        .child(
            block(0.75, 0.08, 0.20, 0.46, p.surface)
                .border_1()
                .border_color(line),
        )
        .children(
            [status[0], p.action, status[1]]
                .into_iter()
                .zip([0.14, 0.278, 0.416])
                .flat_map(|(color, y)| {
                    [
                        block(0.772, y + 0.01, 0.015, 0.024, color.opacity(0.55)).rounded_full(),
                        block(0.797, y + 0.008, 0.09, 0.028, line),
                    ]
                }),
        )
        .into_any_element()
}

/// The wireframe in a frame; two panes split it light and dark.
fn framed(panes: &[Preview], height: f32, border: Hsla, status: [Hsla; 2]) -> AnyElement {
    let frame = div()
        .relative()
        .w_full()
        .h(px(height))
        .overflow_hidden()
        .rounded(px(6.))
        .border_1()
        .border_color(border);
    match panes {
        [light, dark] => frame
            .child(
                div()
                    .absolute()
                    .h_full()
                    .w(relative(0.5))
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .h_full()
                            .w(relative(2.))
                            .child(wireframe(*light, status)),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .h_full()
                    .left(relative(0.5))
                    .w(relative(0.5))
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .h_full()
                            .left(relative(-1.))
                            .w(relative(2.))
                            .child(wireframe(*dark, status)),
                    ),
            )
            .into_any_element(),
        _ => frame
            .children(panes.first().map(|&pane| wireframe(pane, status)))
            .into_any_element(),
    }
}

impl SettingsView {
    /// Puts the themes and the mode the settings name on screen.
    pub(super) fn apply_themes(&self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = if self.settings.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        theme::apply_settings(
            &self.settings,
            &self.appearance.themes,
            mode,
            Some(window),
            cx,
        );
    }

    /// Takes the appearance the workspace changed, such as from a shortcut.
    pub(crate) fn sync_appearance(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        for target in [&mut self.settings, &mut self.saved_settings] {
            target.theme_preset.clone_from(&settings.theme_preset);
            target.theme_light.clone_from(&settings.theme_light);
            target.theme_dark.clone_from(&settings.theme_dark);
            target.dark_mode = settings.dark_mode;
            target.follow_system_appearance = settings.follow_system_appearance;
        }
        cx.notify();
    }

    fn choose_mode(&mut self, choice: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.follow_system_appearance = choice.is_none();
        self.settings.dark_mode = choice.unwrap_or_else(|| theme::system_is_dark(window));
        self.apply_themes(window, cx);
        self.save_settings(cx);
    }

    fn choose_theme(
        &mut self,
        id: &str,
        only_dark: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        theme::pick_theme(&mut self.settings, &self.appearance.themes, id, only_dark);
        self.apply_themes(window, cx);
        self.save_settings(cx);
    }

    // ----- Editor -------------------------------------------------------------

    /// Opens the editor on a copy of theme `id`; `duplicate` saves it as new.
    fn edit_theme(
        &mut self,
        id: &str,
        duplicate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let custom = &self.appearance.themes;
        let own = id
            .strip_prefix(CUSTOM_PREFIX)
            .and_then(|id| custom.iter().find(|theme| theme.id == id));
        let (saved_id, draft) = match own {
            Some(theme) if !duplicate => (Some(theme.id.clone()), theme.clone()),
            Some(theme) => {
                let mut copy = theme.clone();
                copy.name = unique_theme_name(&format!("{} copy", theme.name), custom).0;
                copy.id = theme_id_from_name(&copy.name);
                // A copy is the user's own: an update leaves it alone.
                copy.collection = None;
                (None, copy)
            }
            None => {
                let preset = ThemePreset::from_id(id);
                let (light, dark) = theme::theme_modes(preset.id(), custom);
                let name = unique_theme_name(&format!("{} copy", preset.label()), custom).0;
                let draft = CustomTheme {
                    id: theme_id_from_name(&name),
                    name,
                    light: light.then(|| theme::preset_colors(preset, false)),
                    dark: dark.then(|| theme::preset_colors(preset, true)),
                    ..CustomTheme::default()
                };
                (None, draft)
            }
        };
        let on_screen = cx.theme().is_dark();
        let dark = match (&draft.light, &draft.dark) {
            (Some(_), None) => false,
            (None, Some(_)) => true,
            _ => on_screen,
        };
        let draft = Draft {
            saved_id,
            name: draft.name.clone(),
            theme: draft,
            dark,
            advanced: false,
        };
        self.open_editor(draft, window, cx);
    }

    /// Puts `draft` in the editor and previews it.
    fn open_editor(&mut self, draft: Draft, window: &mut Window, cx: &mut Context<Self>) {
        let name = new_input(window, cx, "Theme name", &draft.name);
        let mut editor = Editor {
            saved_id: draft.saved_id,
            draft: draft.theme,
            dark: draft.dark,
            advanced: draft.advanced,
            name,
            shown: None,
            pickers: Vec::new(),
            _subscriptions: Vec::new(),
        };
        let roles = FAMILIES
            .iter()
            .flat_map(|(_, families)| families.iter())
            .map(|&(_, role)| role);
        for role in roles {
            let color = editor.color(role);
            let picker = cx.new(|cx| ColorPickerState::new(window, cx).default_value(color));
            editor._subscriptions.push(cx.subscribe_in(
                &picker,
                window,
                move |this, _, event: &ColorPickerEvent, window, cx| {
                    if let ColorPickerEvent::Change(Some(color)) = event {
                        this.recolor(role, *color, window, cx);
                    }
                },
            ));
            editor.pickers.push((role, picker));
        }
        theme::preview(&editor.draft, editor.dark, window, cx);
        self.appearance.editor = Some(editor);
        self.appearance.import = None;
        self.appearance.search = None;
        self.status = None;
        cx.notify();
    }

    /// Leaving Settings: the saved looks go back on screen and the unsaved
    /// theme is kept.
    pub(crate) fn park_theme_editor(&mut self, cx: &mut App) {
        let Some(editor) = self.appearance.editor.take() else {
            return;
        };
        let draft = Draft {
            saved_id: editor.saved_id,
            name: editor.name.read(cx).value().to_string(),
            theme: editor.draft,
            dark: editor.dark,
            advanced: editor.advanced,
        };
        cx.default_global::<ParkedEditor>().0 = Some(draft);
        let settings = self.engine.settings().unwrap_or_default();
        let mode = if settings.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        theme::apply_settings(&settings, &self.appearance.themes, mode, None, cx);
    }

    pub(super) fn restore_theme_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = cx.default_global::<ParkedEditor>().0.take() {
            // "Add theme" may be open next to the editor, with a pasted theme in it.
            let import = self.appearance.import.take();
            let search = self.appearance.search.take();
            self.open_editor(draft, window, cx);
            self.appearance.import = import;
            self.appearance.search = search;
        }
    }

    pub(crate) fn theme_editor_open(&self) -> bool {
        self.appearance.editor.is_some()
    }

    /// Opens Appearance with the editor: on the unsaved theme if one is kept,
    /// else on the look in use.
    pub(crate) fn open_theme_editor(
        &mut self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_tab(super::SettingsTab::Appearance, window, cx);
        if self.appearance.editor.is_none() {
            let id = theme::theme_for(&self.settings, &self.appearance.themes, dark).to_owned();
            self.edit_theme(&id, false, window, cx);
        }
    }

    fn recolor(
        &mut self,
        role: &'static str,
        color: Hsla,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = &mut self.appearance.editor else {
            return;
        };
        let (Some(value), dark, advanced) = (hex_of(color), editor.dark, editor.advanced) else {
            return;
        };
        let Some(colors) = editor.colors_mut() else {
            return;
        };
        if advanced {
            update_theme_color(colors, dark, role, &value);
        } else {
            let of = |key: &str| {
                if role == key {
                    value.clone()
                } else {
                    colors.get(key).cloned().unwrap_or_default()
                }
            };
            let made = vivid_theme_colors(dark, &of("canvas"), &of("accent"));
            colors.extend(made);
        }
        editor.sync_pickers(window, cx);
        theme::preview(&editor.draft, dark, window, cx);
        cx.notify();
    }

    fn edit_mode(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.appearance.editor else {
            return;
        };
        editor.dark = dark;
        editor.sync_pickers(window, cx);
        theme::preview(&editor.draft, dark, window, cx);
        cx.notify();
    }

    fn add_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.appearance.editor else {
            return;
        };
        let dark = editor.dark;
        *editor.colors_mut() = Some(default_theme_colors(dark));
        self.edit_mode(dark, window, cx);
    }

    fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.appearance.editor = None;
        self.apply_themes(window, cx);
        cx.notify();
    }

    /// Writes the themes; `false` and a notice when that fails.
    fn store_themes(&mut self, themes: Vec<CustomTheme>, cx: &mut Context<Self>) -> bool {
        match self.engine.save_custom_themes(&themes) {
            Ok(()) => {
                self.appearance.themes = themes;
                true
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't save the theme: {error}").into());
                cx.notify();
                false
            }
        }
    }

    /// Adds `theme` under an unused name and picks it for the modes it has.
    fn add_theme(&mut self, theme: CustomTheme, cx: &mut Context<Self>) -> Option<CustomTheme> {
        match self.engine.add_custom_theme(theme) {
            Ok(added) => {
                self.appearance.themes = self.engine.custom_themes().unwrap_or_default();
                let id = format!("{CUSTOM_PREFIX}{}", added.id);
                theme::pick_theme(&mut self.settings, &self.appearance.themes, &id, None);
                self.save_settings(cx);
                Some(added)
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't save the theme: {error}").into());
                cx.notify();
                None
            }
        }
    }

    fn save_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.appearance.editor else {
            return;
        };
        let mut draft = editor.draft.clone();
        let name = read_text(&editor.name, cx);
        if !name.is_empty() {
            draft.name = name.chars().take(48).collect();
        }
        let saved = match editor.saved_id.clone() {
            None => self.add_theme(draft, cx).is_some(),
            Some(id) => {
                let mut themes = self.appearance.themes.clone();
                themes.retain(|theme| theme.id != id);
                draft.name = unique_theme_name(&draft.name, &themes).0;
                draft.id = id;
                let at = self
                    .appearance
                    .themes
                    .iter()
                    .position(|theme| theme.id == draft.id)
                    .unwrap_or(themes.len());
                themes.insert(at.min(themes.len()), draft);
                self.store_themes(themes, cx)
            }
        };
        if saved {
            self.status = Some("Theme saved.".into());
            self.close_editor(window, cx);
        }
    }

    fn confirm_remove_theme(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(theme) = self.appearance.themes.iter().find(|theme| theme.id == id) else {
            return;
        };
        let title = format!("Remove “{}”?", theme.name);
        let back = match theme.collection {
            Some(_) => "You can restore it by installing the extension again.",
            None => "You can bring it back by importing its JSON file, if you exported it.",
        };
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (owner, id) = (owner.clone(), id.clone());
            alert
                .title(title.clone())
                .description(back)
                .confirm()
                .ok_text("Remove theme")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| this.remove_theme(&id, window, cx));
                    true
                })
        });
    }

    fn remove_theme(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut themes = self.appearance.themes.clone();
        themes.retain(|theme| theme.id != id);
        if !self.store_themes(themes, cx) {
            return;
        }
        let gone = format!("{CUSTOM_PREFIX}{id}");
        let settings = &mut self.settings;
        if settings.theme_preset == gone {
            settings.theme_preset = ThemePreset::default().id().to_owned();
        }
        for half in [&mut settings.theme_light, &mut settings.theme_dark] {
            if half.as_deref() == Some(gone.as_str()) {
                *half = None;
            }
        }
        // Another theme's edits stay, still previewed.
        if self
            .appearance
            .editor
            .as_ref()
            .is_some_and(|editor| editor.saved_id.as_deref() == Some(id))
        {
            self.appearance.editor = None;
        }
        self.apply_themes(window, cx);
        if let Some(editor) = &self.appearance.editor {
            theme::preview(&editor.draft, editor.dark, window, cx);
        }
        self.save_settings(cx);
    }

    // ----- Theme files --------------------------------------------------------

    fn export_theme(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(theme) = self.appearance.themes.iter().find(|theme| theme.id == id) else {
            return;
        };
        let text = theme.export();
        let file = format!("{}.json", theme_id_from_name(&theme.name));
        let directory = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let request = cx.prompt_for_new_path(&directory, Some(&file));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = request.await else {
                return;
            };
            let written = cx
                .background_spawn(async move { std::fs::write(path, text) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match written {
                    Ok(()) => this.status = Some("Theme file exported.".into()),
                    Err(error) => {
                        this.notice = Some(format!("Couldn't export the theme: {error}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn toggle_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.appearance.error = None;
        self.appearance.import = match self.appearance.import {
            Some(_) => None,
            None => Some(cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(4, 10)
                    .placeholder("Paste a theme file or a VS Code theme (JSON)")
            })),
        };
        self.appearance.search = self
            .appearance
            .import
            .is_some()
            .then(|| ThemeSearch::new(window, cx));
        cx.notify();
    }

    /// Adds the theme in `source`; the reason stays on screen when it can't.
    fn import_theme(&mut self, source: &str, window: &mut Window, cx: &mut Context<Self>) {
        let imported = match parse_theme_import(source) {
            Ok(imported) => imported,
            Err(error) => {
                self.appearance.error = Some(error.into());
                cx.notify();
                return;
            }
        };
        let Some(added) = self.add_theme(imported.theme, cx) else {
            return;
        };
        let now = match (added.light.is_some(), added.dark.is_some()) {
            (true, false) => "It’s now your light theme.",
            (false, true) => "It’s now your dark theme.",
            _ => "It’s now active.",
        };
        let warning = imported.warning.unwrap_or_default();
        self.status = Some(format!("{} added. {now} {warning}", added.name).into());
        self.appearance.import = None;
        self.appearance.search = None;
        self.appearance.error = None;
        self.apply_themes(window, cx);
        cx.notify();
    }

    fn pick_theme_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Add theme".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let read = cx
                .background_spawn(async move { read_theme_file(&path) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match read {
                Ok(source) => this.import_theme(&source, window, cx),
                Err(error) => {
                    this.appearance.error = Some(error.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ----- Background ---------------------------------------------------------

    fn pick_background(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use as background".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.change_background(Some(path), cx));
        })
        .detach();
    }

    /// Saves `name` as the background. A failed save shows the saved one again, so
    /// a later save can't name an image that is gone.
    fn save_background(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        self.settings.background_image = name;
        if !self.try_save_settings(cx) {
            self.settings.background_image = self.saved_settings.background_image.clone();
        }
    }

    /// Copies `pick` in and shows it, or removes the background for `None`.
    fn change_background(&mut self, pick: Option<PathBuf>, cx: &mut Context<Self>) {
        self.appearance.background_change += 1;
        let change = self.appearance.background_change;
        // A removal shows at once; its images go after any copy still running.
        if pick.is_none() {
            self.save_background(None, cx);
        }
        let previous = std::mem::replace(&mut self.appearance.background_task, Task::ready(()));
        let engine = self.engine.clone();
        self.appearance.background_task = cx.spawn(async move |this, cx| {
            previous.await;
            let latest = |this: &Self| this.appearance.background_change == change;
            if !this.read_with(cx, |this, _| latest(this)).unwrap_or(false) {
                return;
            }
            if let Some(path) = pick {
                let copier = engine.clone();
                let stored = cx
                    .background_spawn(async move {
                        copier.set_background_image(&path, attachment_preview::check_background)
                    })
                    .await;
                let _ = this.update(cx, |this, cx| match stored {
                    _ if !latest(this) => {}
                    Ok(name) => this.save_background(Some(name), cx),
                    Err(error) => {
                        this.notice = Some(error.to_string().into());
                        cx.notify();
                    }
                });
            }
            // Only the image the saved settings name stays, whatever went wrong above.
            let kept = this.read_with(cx, |this, _| {
                latest(this).then(|| this.saved_settings.background_image.clone())
            });
            let Ok(Some(keep)) = kept else {
                return;
            };
            cx.background_spawn(async move { engine.remove_background_images(keep.as_deref()) })
                .await;
        });
    }

    // ----- Rendering ----------------------------------------------------------

    fn render_mode_tiles(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let custom = &self.appearance.themes;
        let pane = |dark| {
            let id = theme::theme_for(&self.settings, custom, dark);
            theme::preview_colors(id, custom, dark)
        };
        let current = match self.settings.follow_system_appearance {
            true => None,
            false => Some(cx.theme().is_dark()),
        };
        let status = [look.added, cx.theme().warning];
        let locked = self.locked_by(&["follow_system_appearance", "dark_mode"]);
        let fixed = locked.is_some();
        let tiles = [
            (
                None,
                "System",
                "Follow the system appearance",
                vec![pane(false), pane(true)],
            ),
            (Some(false), "Light", "Use light mode", vec![pane(false)]),
            (Some(true), "Dark", "Use dark mode", vec![pane(true)]),
        ];
        let tiles = div()
            .grid()
            .grid_cols(3)
            .gap_3()
            .children(
                tiles
                    .into_iter()
                    .enumerate()
                    .map(|(ix, (mode, label, name, panes))| {
                        let selected = mode == current;
                        Button::new(SharedString::from(format!("color-mode-{ix}")))
                            .outline()
                            .disabled(fixed)
                            .accessibility_label(name)
                            .toggled(selected)
                            .h_auto()
                            .p_2()
                            .border_color(if selected { look.accent } else { look.border })
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .items_center()
                                    .child(framed(&panes, 140., look.border, status))
                                    .child(
                                        div()
                                            .text_xs()
                                            .when(!selected, |d| d.text_color(look.muted))
                                            .child(label),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_mode(mode, window, cx)
                            }))
                    }),
            );
        managed_block(locked, tiles)
    }

    fn render_theme_card(&self, theme: Listed, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let custom = &self.appearance.themes;
        let Listed { id, name } = theme;
        let (light, dark) = theme::theme_modes(&id, custom);
        let panes: Vec<Preview> = [(false, light), (true, dark)]
            .into_iter()
            .filter(|&(_, has)| has)
            .map(|(dark, _)| theme::preview_colors(&id, custom, dark))
            .collect();
        let picked = |dark| theme::theme_for(&self.settings, custom, dark) == id;
        let selected = (light && picked(false)) || (dark && picked(true));
        let own = id.strip_prefix(CUSTOM_PREFIX).map(str::to_owned);
        let locked = self.locked_by(&["theme_preset", "theme_light", "theme_dark"]);
        let fixed = locked.is_some();

        let action = |key: &str, icon, label: String| {
            Button::new(SharedString::from(format!("theme-{key}-{id}")))
                .ghost()
                .xsmall()
                .icon(Icon::new(icon))
                .tooltip(label.clone())
                .accessibility_label(label)
        };
        let copy = {
            let id = id.clone();
            action("duplicate", IconName::Copy, format!("Duplicate {name}")).on_click(
                cx.listener(move |this, _, window, cx| this.edit_theme(&id, true, window, cx)),
            )
        };
        let mut actions = h_flex().gap_0p5().child(copy);
        if let Some(own) = own {
            let edit = {
                let id = id.clone();
                action("edit", IconName::Pencil, format!("Edit {name}")).on_click(
                    cx.listener(move |this, _, window, cx| this.edit_theme(&id, false, window, cx)),
                )
            };
            let export = {
                let own = own.clone();
                action("export", IconName::Download, format!("Export {name}"))
                    .on_click(cx.listener(move |this, _, _, cx| this.export_theme(&own, cx)))
            };
            let remove =
                action("remove", IconName::Trash, format!("Remove {name}")).on_click(cx.listener(
                    move |this, _, window, cx| this.confirm_remove_theme(own.clone(), window, cx),
                ));
            actions = actions.child(edit).child(export).child(remove);
        }

        let halves = h_flex().gap_1().children(
            [(false, light, "Light"), (true, dark, "Dark")]
                .into_iter()
                .filter(|&(_, has, _)| has)
                .map(|(dark, _, label)| {
                    let id = id.clone();
                    let on = picked(dark);
                    Button::new(SharedString::from(format!("theme-{label}-{id}")))
                        .xsmall()
                        .ghost()
                        .label(label)
                        .accessibility_label(format!("{label}: {name}"))
                        .toggled(on)
                        .disabled(fixed)
                        .when(on, |b| b.bg(look.active).text_color(look.fg))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose_theme(&id, Some(dark), window, cx)
                        }))
                }),
        );

        let status = [look.added, cx.theme().warning];
        let use_it =
            {
                let id = id.clone();
                Button::new(SharedString::from(format!("preset-{id}")))
                    .ghost()
                    .accessibility_label(name.clone())
                    .toggled(selected)
                    .disabled(fixed)
                    .h_auto()
                    .p_0()
                    .child(framed(&panes, 128., look.border, status))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_theme(&id, None, window, cx)
                    }))
            };

        v_flex()
            .flex_1()
            .min_w(CARD_W)
            .p_1p5()
            .gap_1p5()
            .rounded(look.radius)
            .border_1()
            .border_color(if selected { look.accent } else { look.border })
            .children(locked.map(|by| div().text_xs().child(format!("Managed by {by}"))))
            .child(use_it)
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_medium()
                            .child(name.clone()),
                    )
                    .when(selected, |row| {
                        row.child(Icon::new(IconName::Check).xsmall().text_color(look.accent))
                    }),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(halves)
                    .child(actions),
            )
            .into_any_element()
    }

    fn render_import(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let text = self.appearance.import.as_ref()?;
        Some(
            v_flex()
                .p_4()
                .gap_2()
                .child(div().text_sm().child("Add a theme"))
                .children(self.render_theme_search(look, cx))
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(div().flex_1().h_px().bg(look.border))
                        .child(
                            div()
                                .text_xs()
                                .text_color(look.muted)
                                .child("OR IMPORT A FILE"),
                        )
                        .child(div().flex_1().h_px().bg(look.border)),
                )
                .child(div().text_xs().text_color(look.muted).child(
                    "A theme file or a VS Code color theme, up to 256 KB. Importing never \
                     replaces a theme you already have.",
                ))
                .child(Textarea::new(text).aria_label("Theme JSON"))
                .children(
                    self.appearance
                        .error
                        .clone()
                        .map(|error| div().text_xs().text_color(cx.theme().danger).child(error)),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("theme-import-pasted")
                                .primary()
                                .small()
                                .label("Add")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(text) = &this.appearance.import {
                                        let source = text.read(cx).value().to_string();
                                        this.import_theme(&source, window, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new("theme-import-file")
                                .outline()
                                .small()
                                .label("Choose file…")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick_theme_file(window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_editor(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let editor = self.appearance.editor.as_ref()?;
        let present = editor.colors().is_some();
        let mode = self.segmented(
            "theme-editor-mode",
            "Edit the look for",
            &[("Light", false), ("Dark", true)],
            editor.dark,
            |this, dark, window, cx| this.edit_mode(dark, window, cx),
            cx,
        );
        let advanced = Switch::new("theme-editor-advanced")
            .label("Advanced")
            .checked(editor.advanced)
            .on_click(cx.listener(|this, on: &bool, window, cx| {
                if let Some(editor) = &mut this.appearance.editor {
                    editor.advanced = *on;
                    // The blinking role may have no button in the other editor.
                    if editor.shown.take().is_some() {
                        theme::preview(&editor.draft, editor.dark, window, cx);
                    }
                    cx.notify();
                }
            }));
        let shown = editor.shown.as_ref().map(|(role, _)| *role);
        let picker = |label: &'static str, role: &'static str| {
            let state = editor.pickers.iter().find(|(r, _)| *r == role);
            state.map(|(_, state)| {
                let on = shown == Some(role);
                // A colour nothing is drawn with has nothing to show.
                let drawn = editor.colors().is_some_and(|colors| {
                    theme_usage::is_drawn(colors, editor.dark, role, editor.advanced)
                });
                let name = if drawn {
                    let (does, hint) = match on {
                        true => ("Hide", "Hide where"),
                        false => ("Show", "Show where"),
                    };
                    Button::new(SharedString::from(format!("theme-usage-{role}")))
                        .ghost()
                        .xsmall()
                        .label(label)
                        .toggled(on)
                        .when(on, |b| b.bg(look.active).text_color(look.fg))
                        .accessibility_label(format!("{does} {label} usage"))
                        .tooltip(format!("{hint} {label} is used"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_usage(role, window, cx)
                        }))
                        .into_any_element()
                } else {
                    div().px_2().text_xs().child(label).into_any_element()
                };
                h_flex()
                    .w(px(190.))
                    .gap_2()
                    .items_center()
                    .child(ColorPicker::new(state).accessibility_label(label).small())
                    .child(name)
            })
        };
        let groups: Vec<(&str, &[(&str, &str)])> = if editor.advanced {
            FAMILIES.to_vec()
        } else {
            vec![("Colors", &SIMPLE_ROLES)]
        };
        let swatches = groups.into_iter().map(|(title, families)| {
            v_flex()
                .gap_1p5()
                .child(div().text_xs().text_color(look.muted).child(title))
                .child(
                    h_flex().flex_wrap().gap_2().children(
                        families
                            .iter()
                            .filter_map(|&(label, role)| picker(label, role)),
                    ),
                )
        });
        let title = if editor.saved_id.is_some() {
            "Edit theme"
        } else {
            "Create theme"
        };
        Some(
            v_flex()
                .p_4()
                .gap_3()
                .child(div().text_sm().font_medium().child(title))
                .child(
                    h_flex()
                        .gap_3()
                        .flex_wrap()
                        .items_center()
                        .child(
                            div()
                                .w(px(220.))
                                .child(Input::new(&editor.name).aria_label("Theme name")),
                        )
                        .child(mode)
                        .child(advanced),
                )
                .when(present, |this| this.children(swatches))
                .when(!present, |this| {
                    let which = if editor.dark { "dark" } else { "light" };
                    this.child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(look.muted)
                                    .child(format!("This theme has no {which} palette.")),
                            )
                            .child(
                                Button::new("theme-editor-add-palette")
                                    .outline()
                                    .small()
                                    .label(format!("Add {which} palette"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_palette(window, cx)
                                    })),
                            ),
                    )
                })
                .child(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("theme-editor-cancel")
                                .outline()
                                .small()
                                .label("Cancel")
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.close_editor(window, cx)
                                    }),
                                ),
                        )
                        .child(
                            Button::new("theme-editor-save")
                                .primary()
                                .small()
                                .label("Save")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.save_theme(window, cx)),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_font_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let separate = self.settings.separate_fonts;
        let mut rows: Vec<AnyElement> = self
            .appearance
            .fonts
            .iter()
            .filter(|(slot, _)| separate || matches!(slot, FontSlot::Interface | FontSlot::Code))
            .map(|(slot, select)| self.render_font_row(*slot, select, look, cx))
            .collect();
        let locked = self.locked_by(&["word_wrap"]);
        let wrap = Switch::new("word-wrap")
            .accessibility_label("Word wrap")
            .checked(self.settings.word_wrap)
            .disabled(locked.is_some())
            .on_click(cx.listener(|this, on: &bool, window, cx| {
                let on = *on;
                this.set(cx, |s| s.word_wrap = on);
                theme::apply_fonts(&this.settings, cx);
                window.refresh();
            }));
        rows.push(setting_row(
            look,
            "Word wrap",
            // Code blocks in messages always wrap: the library cannot scroll them.
            Some("Wrap long lines in diffs and file previews.".into()),
            managed_note(locked, wrap),
        ));
        let locked = self.locked_by(&["separate_fonts"]);
        let separate_switch = Switch::new("separate-fonts")
            .accessibility_label("Separate fonts")
            .checked(separate)
            .disabled(locked.is_some())
            .on_click(cx.listener(|this, on: &bool, _, cx| {
                let on = *on;
                this.set(cx, |s| s.separate_fonts = on);
                theme::apply_fonts(&this.settings, cx);
            }));
        rows.push(setting_row(
            look,
            "Separate fonts",
            Some("Set the prompt, code, and terminal fonts separately instead of one monospace font.".into()),
            managed_note(locked, separate_switch),
        ));
        rows
    }

    /// A font's family and size side by side, with a sample under them.
    fn render_font_row(
        &self,
        slot: FontSlot,
        select: &FontSelect,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let separate = self.settings.separate_fonts;
        let (title, about) = match slot {
            FontSlot::Interface => (
                slot.label(),
                "Everything outside code blocks and the terminal.",
            ),
            FontSlot::Prompt => (
                slot.label(),
                "Only the box you write prompts in. Mono works well here.",
            ),
            FontSlot::Code if !separate => (
                "Monospace font",
                "Code blocks, diffs, file previews, and the terminal.",
            ),
            FontSlot::Code => (slot.label(), "Code blocks, diffs, and file previews."),
            FontSlot::Terminal => (
                slot.label(),
                "Terminal output, independent from code blocks and diffs.",
            ),
        };
        let size = match slot {
            FontSlot::Interface => self.segmented(
                "ui-font",
                "Interface font size",
                &FONT_SIZES[4..13],
                self.settings.font_size,
                |this, size, _, cx| {
                    this.settings.font_size = size;
                    theme::apply_typography(size, this.settings.mono_font_size, cx);
                    this.save_settings(cx);
                },
                cx,
            ),
            FontSlot::Prompt => self.segmented(
                "prompt-font-size",
                "Prompt font size",
                &FONT_SIZES[4..13],
                self.settings.prompt_font_size,
                |this, size, window, cx| {
                    this.set(cx, |s| s.prompt_font_size = size);
                    theme::apply_fonts(&this.settings, cx);
                    window.refresh();
                },
                cx,
            ),
            FontSlot::Code => self.segmented(
                "mono-font",
                "Code font size",
                &FONT_SIZES[2..11],
                self.settings.mono_font_size,
                |this, size, _, cx| {
                    this.settings.mono_font_size = size;
                    theme::apply_typography(this.settings.font_size, size, cx);
                    this.save_settings(cx);
                },
                cx,
            ),
            FontSlot::Terminal => self.segmented(
                "terminal-font-size",
                "Terminal font size",
                &FONT_SIZES,
                self.settings.terminal_font_size,
                |this, size, window, cx| {
                    this.set(cx, |s| s.terminal_font_size = size);
                    theme::apply_fonts(&this.settings, cx);
                    window.refresh();
                },
                cx,
            ),
        };
        let locked = self.locked_by(&[match slot {
            FontSlot::Interface => "ui_font",
            FontSlot::Prompt => "prompt_font",
            FontSlot::Code => "code_font",
            FontSlot::Terminal => "terminal_font",
        }]);
        let control = h_flex()
            .gap_2()
            .child(
                div().w(px(200.)).child(
                    Select::new(select)
                        .disabled(locked.is_some())
                        .accessibility_label(slot.label())
                        .search_placeholder("Search fonts…")
                        .small()
                        // As the size beside it.
                        .h(px(32.)),
                ),
            )
            .child(size);
        let samples = match slot {
            FontSlot::Interface if !separate => vec![self.prompt_sample(cx)],
            FontSlot::Interface => Vec::new(),
            FontSlot::Prompt => vec![self.prompt_sample(cx)],
            FontSlot::Code if !separate => vec![code_sample(cx), terminal_sample(cx)],
            FontSlot::Code => vec![code_sample(cx)],
            FontSlot::Terminal => vec![terminal_sample(cx)],
        };
        v_flex()
            .child(setting_row(
                look,
                title,
                Some(about.into()),
                managed_note(locked, control),
            ))
            .when(!samples.is_empty(), |row| {
                row.child(v_flex().px_4().pb_3().gap_2().children(samples))
            })
            .into_any_element()
    }

    fn prompt_sample(&self, cx: &Context<Self>) -> AnyElement {
        sample_box(cx)
            .bg(cx.theme().background)
            .font_family(theme::prompt_font(cx))
            .map(|sample| match theme::prompt_font_size() {
                Some(size) => sample.text_size(size),
                None => sample.text_sm(),
            })
            .child("Fix the flaky test in surface.rs and align the header before shipping.")
            .into_any_element()
    }

    fn render_math_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let locked = self.locked_by(&["render_math"]);
        let math = Switch::new("render-math")
            .accessibility_label("Render math")
            .checked(self.settings.render_math)
            .disabled(locked.is_some())
            .on_click(cx.listener(|this, on: &bool, window, cx| {
                let on = *on;
                this.set(cx, |s| s.render_math = on);
                theme::apply_fonts(&this.settings, cx);
                window.refresh();
            }));
        setting_row(
            look,
            "Render math",
            Some("Typeset LaTeX in agent replies and Markdown previews.".into()),
            managed_note(locked, math),
        )
    }

    fn render_background(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let set = self.settings.background_image.is_some();
        let locked = self.locked_by(&["background_image"]);
        let controls = h_flex()
            .gap_2()
            .child(
                Button::new("background-choose")
                    .outline()
                    .small()
                    .label("Choose image…")
                    .disabled(locked.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.pick_background(cx))),
            )
            .child(
                Button::new("background-remove")
                    .outline()
                    .small()
                    .label("Remove")
                    .disabled(!set)
                    .on_click(cx.listener(|this, _, _, cx| this.change_background(None, cx))),
            );
        setting_row(
            look,
            "Background image",
            Some("Shown behind the conversation. JPEG, PNG or WebP, up to 16 MB.".into()),
            controls,
        )
    }

    pub(super) fn render_appearance_tab(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);

        let mode_tiles = self.render_mode_tiles(&look, cx);
        let cards: Vec<AnyElement> = listed_themes(&self.appearance.themes)
            .into_iter()
            .map(|theme| self.render_theme_card(theme, &look, cx))
            .collect();
        let grid = h_flex()
            .p_4()
            .gap_2()
            .flex_wrap()
            .items_start()
            .children(cards)
            // Keep the cards of the last row as wide as the others.
            .children((0..4).map(|_| div().flex_1().min_w(CARD_W)))
            .into_any_element();
        let actions = h_flex()
            .gap_2()
            .child(
                Button::new("theme-create")
                    .outline()
                    .xsmall()
                    .label("Create theme")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let dark = cx.theme().is_dark();
                        let id = theme::theme_for(&this.settings, &this.appearance.themes, dark)
                            .to_owned();
                        this.edit_theme(&id, true, window, cx);
                    })),
            )
            .child(
                Button::new("theme-add")
                    .outline()
                    .xsmall()
                    .label("Add theme")
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_import(window, cx))),
            )
            .into_any_element();
        let mut theme_rows = vec![grid];
        // The open panel goes first, where the click that opened it can be seen.
        for panel in [self.render_import(&look, cx), self.render_editor(&look, cx)]
            .into_iter()
            .flatten()
        {
            theme_rows.insert(0, panel);
        }
        let section_theme = v_flex()
            .gap_4()
            .child(section_with_action(&look, "Color scheme", None, mode_tiles))
            .child(section_with_action(
                &look,
                Group::Theme.title(),
                Some(actions),
                card(&look, theme_rows),
            ))
            .into_any_element();

        let motion = self.segmented(
            "motion-mode",
            "Reduced motion",
            &[("Follow system", false), ("Always reduce", true)],
            self.settings.always_reduce_motion,
            |this, forced, _, cx| {
                let old = this.settings.always_reduce_motion;
                this.settings.always_reduce_motion = forced;
                if this.try_save_settings(cx) {
                    crate::motion_preference::choose(this.settings.always_reduce_motion, cx);
                } else {
                    this.settings.always_reduce_motion = old;
                }
            },
            cx,
        );
        let section_motion = section_with_action(
            &look,
            Group::Motion.title(),
            None,
            card(
                &look,
                vec![setting_row(
                    &look,
                    "Reduced motion",
                    Some("Use your system setting or reduce animations in Perihelion only.".into()),
                    motion,
                )],
            ),
        );

        let chat_width = self.choice(
            "chat-width",
            "Chat width",
            ChatWidth::ALL
                .iter()
                .map(|width| (width.label().into(), *width))
                .collect(),
            self.settings.message_width,
            |s, width| s.message_width = width,
            cx,
        );
        let preview_width = self.choice(
            "html-preview-width",
            "HTML preview width",
            HtmlPreviewWidth::ALL
                .iter()
                .map(|width| (width.label().into(), *width))
                .collect(),
            self.settings.html_preview_width,
            |s, width| s.html_preview_width = width,
            cx,
        );
        let effort = self.segmented(
            "effort-display",
            "Effort display",
            &[("Word", false), ("Bars", true)],
            self.settings.effort_bars,
            |this, bars, _, cx| this.set(cx, |s| s.effort_bars = bars),
            cx,
        );
        let type_rows = self.render_font_rows(&look, cx);

        let interface_rows = vec![
            self.render_contrast(&look, cx),
            self.render_thread_details_row(&look, cx),
            self.switch_row(
                &look,
                "shared-panel-width",
                "Shared panel width",
                "Use one right panel width in every thread. When off, each thread keeps its own width.",
                self.settings.shared_panel_width,
                |s, v| s.shared_panel_width = v,
                cx,
            ),
            setting_row(
                &look,
                "Chat width",
                Some("Set how wide messages and the composer can grow on large screens.".into()),
                chat_width,
            ),
            setting_row(
                &look,
                "HTML preview width",
                Some(
                    "Let HTML previews in a chat grow wider than its messages, which stay centered."
                        .into(),
                ),
                preview_width,
            ),
            setting_row(
                &look,
                "Effort display",
                Some(
                    "Show reasoning effort in the composer as its name, such as High, or as bars."
                        .into(),
                ),
                effort,
            ),
            self.render_math_row(&look, cx),
            self.render_panel_animations(&look, cx),
            self.switch_row(
                &look,
                "composer-context",
                "Composer context",
                "Keep branch and worktree controls below the composer after a thread starts.",
                self.settings.composer_context,
                |s, v| s.composer_context = v,
                cx,
            ),
            self.switch_row(
                &look,
                "thread-groups",
                "Thread groups",
                "Beta. In the sidebar, choose Add to group… or Move to group… (under Organize if shown). Forks and agent-started threads join automatically. Subagents stay separate.",
                self.settings.thread_groups_enabled,
                |s, v| s.thread_groups_enabled = v,
                cx,
            ),
            self.switch_row(
                &look,
                "thread-group-tint",
                "Group color background",
                "Tint a thread group and its threads with the group's color.",
                self.settings.thread_group_tint,
                |s, v| s.thread_group_tint = v,
                cx,
            ),
        ];
        let section_interface = section_with_action(
            &look,
            Group::Interface.title(),
            None,
            card(&look, interface_rows),
        );
        let section_type =
            section_with_action(&look, Group::Type.title(), None, card(&look, type_rows));

        let section_background = section_with_action(
            &look,
            Group::Background.title(),
            None,
            card(&look, vec![self.render_background(&look, cx)]),
        );

        vec![
            (Group::Theme, section_theme),
            (Group::Interface, section_interface),
            (Group::Motion, section_motion),
            (Group::Type, section_type),
            (Group::Background, section_background),
            (Group::Portable, self.render_portable(cx)),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;

    #[test]
    fn a_picked_colour_round_trips_to_hex() {
        for value in ["#102030", "#ff000080", "#ffffff"] {
            assert_eq!(hex_of(hsla_of(value).unwrap()).as_deref(), Some(value));
        }
        assert!(hsla_of("102030").is_none());
    }

    #[test]
    fn every_editable_role_has_a_default_colour() {
        let defaults = default_theme_colors(true);
        let extras = perihelion_engine::PERIHELION_THEME_ROLES;
        for (_, families) in FAMILIES {
            for (label, role) in families {
                assert!(
                    defaults.contains_key(*role) || extras.contains(role),
                    "{label}: {role}"
                );
            }
        }
    }

    #[gpui_kit::test]
    fn the_last_background_pick_or_removal_wins(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let _window = cx.open_window(gpui_kit::size(px(950.), px(750.)), |window, app| {
            let settings =
                app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(settings.clone());
            gpui_kit::base::Root::new(settings, window, app)
        });
        let view = view.unwrap();
        // Two pictures that differ in size, to tell the copies apart.
        let picture = |side: u32| {
            let path = data.path().join(format!("{side}.png"));
            image::RgbImage::new(side, side).save(&path).unwrap();
            path
        };
        let (first, second) = (picture(2), picture(3));
        let stored = || {
            std::fs::read_dir(data.path())
                .unwrap()
                .filter(|entry| {
                    let name = entry.as_ref().unwrap().file_name();
                    name.to_string_lossy().starts_with("background-")
                })
                .count()
        };
        let pick = |cx: &mut gpui_kit::TestAppContext, path: Option<&PathBuf>| {
            view.update(cx, |view, cx| view.change_background(path.cloned(), cx));
        };

        pick(cx, Some(&first));
        pick(cx, Some(&second));
        cx.run_until_parked();
        let name = engine.settings().unwrap().background_image.unwrap();
        assert_eq!(
            std::fs::read(engine.background_image_path(&name)).unwrap(),
            std::fs::read(&second).unwrap()
        );
        assert_eq!(stored(), 1);

        // Removed while the next pick is still being read.
        pick(cx, Some(&first));
        pick(cx, None);
        cx.run_until_parked();
        assert_eq!(engine.settings().unwrap().background_image, None);
        assert_eq!(stored(), 0);

        // A pick that fails right after a removal still leaves nothing behind.
        pick(cx, Some(&first));
        cx.run_until_parked();
        assert_eq!(stored(), 1);
        pick(cx, None);
        pick(cx, Some(&data.path().join("missing.png")));
        cx.run_until_parked();
        assert_eq!(engine.settings().unwrap().background_image, None);
        assert_eq!(stored(), 0);

        // A pick or removal that can't be saved leaves the saved image in place, also
        // after a later save.
        pick(cx, Some(&first));
        cx.run_until_parked();
        let kept = engine.settings().unwrap().background_image;
        let database = rusqlite::Connection::open(data.path().join("perihelion.db")).unwrap();
        for change in [Some(&second), None] {
            database
                .execute_batch(
                    "CREATE TRIGGER full BEFORE UPDATE ON kv BEGIN SELECT RAISE(FAIL, 'full'); END;
                     CREATE TRIGGER new BEFORE INSERT ON kv BEGIN SELECT RAISE(FAIL, 'full'); END;",
                )
                .unwrap();
            pick(cx, change);
            cx.run_until_parked();
            view.read_with(cx, |view, _| assert!(view.notice.is_some()));
            database
                .execute_batch("DROP TRIGGER full; DROP TRIGGER new;")
                .unwrap();
            view.update(cx, |view, cx| {
                view.set(cx, |s| s.shared_panel_width = !s.shared_panel_width)
            });
            assert_eq!(engine.settings().unwrap().background_image, kept);
            assert!(
                engine
                    .background_image_path(kept.as_ref().unwrap())
                    .exists()
            );
            assert_eq!(stored(), 1);
        }
    }

    #[gpui_kit::test]
    fn themes_are_added_edited_and_removed(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(950.), px(750.)), |window, app| {
            let settings =
                app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(settings.clone());
            gpui_kit::base::Root::new(settings, window, app)
        });
        let view = view.unwrap();
        cx.update_window(handle.into(), |_, window, app| {
            view.update(app, |view, cx| {
                // A dark-only theme takes the dark side and nothing else.
                let file = r##"{"version":1,"name":"Ink","appearance":"dark","colors":{"canvas":"#000011"}}"##;
                view.import_theme(file, window, cx);
                assert_eq!(view.settings.theme_dark.as_deref(), Some("custom:ink"));
                assert_eq!(view.settings.theme_light, None);
                view.import_theme("{}", window, cx);
                assert!(view.appearance.error.is_some());
                assert_eq!(view.appearance.themes.len(), 1);

                // Cancel keeps nothing.
                view.edit_theme("perihelion", true, window, cx);
                view.close_editor(window, cx);
                assert_eq!(view.appearance.themes.len(), 1);

                // Saving an edit keeps the id under a new name.
                view.edit_theme("custom:ink", false, window, cx);
                let name = view.appearance.editor.as_ref().unwrap().name.clone();
                name.update(cx, |name, cx| name.set_value("Deep ink", window, cx));
                view.save_theme(window, cx);
                assert_eq!(view.appearance.themes[0].id, "ink");
                assert_eq!(view.appearance.themes[0].name, "Deep ink");

                // Removing another theme keeps the edits to this one.
                view.import_theme(&file.replace("Ink", "Other"), window, cx);
                view.edit_theme("custom:ink", false, window, cx);
                view.remove_theme("other", window, cx);
                assert_eq!(
                    view.appearance.editor.as_ref().unwrap().saved_id.as_deref(),
                    Some("ink")
                );
                view.remove_theme("ink", window, cx);
                assert!(view.appearance.editor.is_none());
                assert_eq!(view.settings.theme_dark, None);
            });
        })
        .unwrap();
        assert!(engine.custom_themes().unwrap().is_empty());
        assert_eq!(engine.settings().unwrap().theme_dark, None);
    }

    #[gpui_kit::test]
    fn a_pasted_theme_waits_while_settings_is_closed(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let window =
            cx.add_window(|window, cx| SettingsView::new_unprobed(engine, None, window, cx));
        window
            .update(cx, |view, window, cx| {
                let file = r##"{"version":1,"name":"Ink","appearance":"dark","colors":{"canvas":"#000011"}}"##;
                view.import_theme(file, window, cx);
                view.edit_theme("custom:ink", false, window, cx);
                view.toggle_import(window, cx);
                let text = view.appearance.import.clone().unwrap();
                text.update(cx, |text, cx| text.set_value("{pasted", window, cx));
                view.park_theme_editor(cx);
                view.restore_theme_editor(window, cx);
                assert!(view.appearance.editor.is_some());
                let text = view.appearance.import.clone().unwrap();
                assert_eq!(text.read(cx).value().as_ref(), "{pasted");
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn the_pasted_theme_field_has_a_name(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let handle = cx.open_window(gpui_kit::size(px(950.), px(2000.)), |window, app| {
            let view = app.new(|cx| {
                let mut view = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                view.select_tab(super::super::SettingsTab::Appearance, window, cx);
                view.toggle_import(window, cx);
                view
            });
            gpui_kit::base::Root::new(view, window, app)
        });
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(
                window
                    .find_all("input-state")
                    .iter()
                    .any(|input| input.label() == Some("Theme JSON"))
            );
        })
        .unwrap();
    }
}
