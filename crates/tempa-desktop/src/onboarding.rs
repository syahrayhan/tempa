//! First-run onboarding wizard: four clickable steps (Welcome, Look & Theme,
//! AI Agents, Ready). Theme, font size, default agent and runtime mode apply
//! and persist live, so the user sees the app change as they choose.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, ThemeMode,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, Div, EventEmitter, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Window, div, img, prelude::FluentBuilder as _, px,
};
use tempa_engine::{AgentChoice, AppSettings, Engine, RuntimeMode};

use crate::theme::{self, ThemePreset};

/// Events emitted by [`OnboardingView`].
#[derive(Clone, Debug)]
pub enum OnboardingEvent {
    /// Leave onboarding and show the workspace.
    Finish,
    /// Leave onboarding, then ask the user for a project folder.
    OpenFolder,
    /// Leave onboarding, then open the built-in demo project.
    OpenDemo,
    /// Settings changed and were persisted.
    SettingsChanged(Box<AppSettings>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    Welcome,
    Look,
    Agents,
    Ready,
}

impl Step {
    const ALL: [Step; 4] = [Self::Welcome, Self::Look, Self::Agents, Self::Ready];

    fn label(self) -> &'static str {
        match self {
            Self::Welcome => "Welcome",
            Self::Look => "Look & Theme",
            Self::Agents => "AI Agents",
            Self::Ready => "Ready",
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    fn next(self) -> Option<Step> {
        Self::ALL.get(self.index() + 1).copied()
    }

    fn prev(self) -> Option<Step> {
        self.index().checked_sub(1).map(|i| Self::ALL[i])
    }
}

const FONT_SIZES: [u16; 3] = [12, 13, 14];

const SHORTCUTS: [(&str, &str); 6] = [
    ("⌘K", "Command Palette"),
    ("⌘B", "File Explorer"),
    ("⌘J", "Terminal"),
    ("⌘N", "New Chat"),
    ("⌘,", "Settings"),
    ("/", "Slash Commands"),
];

const FEATURES: [(IconName, &str, &str); 3] = [
    (
        IconName::Bot,
        "Multi-Agent & Handoff",
        "Switch between Antigravity, Claude, OpenCode, Codex & custom ACP mid-thread.",
    ),
    (
        IconName::GitBranch,
        "Isolated Worktrees & Review",
        "Safe per-chat branches, unified/split diff, checkpoints & PRs.",
    ),
    (
        IconName::SquareTerminal,
        "Terminal, Explorer & Memory",
        "Built-in PTY shells, file explorer, and code-anchored memory.",
    ),
];

/// Colours and metrics shared by every card.
struct Look {
    foreground: Hsla,
    secondary: Hsla,
    muted: Hsla,
    faint: Hsla,
    border: Hsla,
    surface: Hsla,
    inset: Hsla,
    hover: Hsla,
    accent: Hsla,
    accent_surface: Hsla,
    added: Hsla,
    added_surface: Hsla,
    removed: Hsla,
    radius: Pixels,
    mono: SharedString,
}

impl Look {
    fn new(cx: &App) -> Self {
        let palette = theme::palette(cx);
        let theme = cx.theme();
        Self {
            foreground: theme.foreground,
            secondary: palette.text_secondary,
            muted: theme.muted_foreground,
            faint: palette.text_faint,
            border: theme.border,
            surface: palette.surface,
            inset: palette.inset,
            hover: theme.list_hover,
            accent: palette.accent,
            accent_surface: palette.accent_surface,
            added: palette.added,
            added_surface: palette.added_surface,
            removed: palette.removed,
            radius: theme.radius_lg,
            mono: theme.mono_font_family.clone(),
        }
    }
}

/// A clickable card: accent border and wash when selected, hover tint otherwise.
fn selectable(id: SharedString, look: &Look, selected: bool) -> Stateful<Div> {
    let hover = look.hover;
    div()
        .id(id)
        .cursor_pointer()
        .rounded(look.radius)
        .border_1()
        .border_color(if selected { look.accent } else { look.border })
        .bg(if selected {
            look.accent_surface
        } else {
            look.surface
        })
        .when(!selected, |d| d.hover(move |s| s.bg(hover)))
}

/// A rounded square holding one icon.
fn icon_tile(look: &Look, icon: IconName) -> Div {
    h_flex()
        .size(px(36.))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(look.radius)
        .bg(look.accent_surface)
        .child(Icon::new(icon).text_color(look.accent))
}

fn badge(text: &'static str, color: Hsla, bg: Hsla) -> Div {
    div()
        .flex_none()
        .px_2()
        .py_0p5()
        .rounded(px(999.))
        .text_xs()
        .font_medium()
        .text_color(color)
        .bg(bg)
        .child(text)
}

fn section(
    look: &Look,
    title: &'static str,
    hint: Option<&'static str>,
    body: AnyElement,
) -> AnyElement {
    v_flex()
        .gap_2()
        .child(
            v_flex()
                .gap_0p5()
                .child(div().text_sm().font_semibold().child(title))
                .when_some(hint, |d, hint| {
                    d.child(div().text_xs().text_color(look.muted).child(hint))
                }),
        )
        .child(body)
        .into_any_element()
}

fn keycap(look: &Look, key: &'static str) -> Div {
    h_flex()
        .min_w(px(28.))
        .flex_none()
        .px_2()
        .py_0p5()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .border_1()
        .border_color(look.border)
        .bg(look.inset)
        .text_xs()
        .font_family(look.mono.clone())
        .text_color(look.foreground)
        .child(key)
}

/// The first-run wizard.
pub struct OnboardingView {
    engine: Engine,
    step: Step,
    settings: AppSettings,
    agents: Vec<AgentChoice>,
    /// Error text, shown in the error colour.
    notice: Option<SharedString>,
}

impl EventEmitter<OnboardingEvent> for OnboardingView {}

impl OnboardingView {
    pub fn new(engine: Engine, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        let settings = engine.settings().unwrap_or_default();
        let agents = engine.agents();
        Self {
            engine,
            step: Step::Welcome,
            settings,
            agents,
            notice: None,
        }
    }

    fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        self.step = step;
        if step == Step::Agents {
            self.agents = self.engine.agents();
        }
        cx.notify();
    }

    /// Persists `self.settings` and tells the workspace.
    fn save(&mut self, cx: &mut Context<Self>) {
        match self.engine.save_settings(&self.settings) {
            Ok(()) => {
                self.notice = None;
                cx.emit(OnboardingEvent::SettingsChanged(Box::new(
                    self.settings.clone(),
                )));
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't save settings: {error}").into());
            }
        }
        cx.notify();
    }

    /// Marks onboarding done, persists, then emits `event`.
    fn leave(&mut self, event: OnboardingEvent, cx: &mut Context<Self>) {
        self.settings.onboarding_completed = true;
        self.save(cx);
        if self.notice.is_none() {
            cx.emit(event);
        }
    }

    fn pick_mode(&mut self, mode: ThemeMode, window: &mut Window, cx: &mut Context<Self>) {
        let preset = ThemePreset::from_id(&self.settings.theme_preset);
        theme::apply_preset(preset, mode, Some(window), cx);
        // Single-mode presets ignore `mode`; record what is really on screen.
        self.settings.dark_mode = cx.theme().is_dark();
        self.save(cx);
    }

    fn pick_preset(&mut self, preset: ThemePreset, window: &mut Window, cx: &mut Context<Self>) {
        let mode = preset.default_mode();
        self.settings.theme_preset = preset.id().to_owned();
        self.settings.dark_mode = mode.is_dark();
        theme::apply_preset(preset, mode, Some(window), cx);
        self.save(cx);
    }

    fn pick_font_size(&mut self, size: u16, cx: &mut Context<Self>) {
        self.settings.font_size = size;
        theme::apply_typography(size, self.settings.mono_font_size, cx);
        self.save(cx);
    }

    fn pick_agent(&mut self, id: String, cx: &mut Context<Self>) {
        self.settings.default_provider_id = Some(id);
        self.save(cx);
    }

    fn pick_runtime(&mut self, mode: RuntimeMode, cx: &mut Context<Self>) {
        self.settings.runtime_mode = mode;
        self.save(cx);
    }

    // ----- Chrome ------------------------------------------------------------

    fn render_top_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .px_6()
            .py_3()
            .gap_3()
            .items_center()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        img(theme::logo_image())
                            .size(px(20.))
                            .flex_none()
                            .rounded(px(5.)),
                    )
                    .child(div().text_sm().font_semibold().child("Tempa")),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_center()
                    .gap_1()
                    .flex_wrap()
                    .children(Step::ALL.iter().map(|&step| {
                        let current = self.step == step;
                        let done = step.index() < self.step.index();
                        Button::new(SharedString::from(format!("step-{}", step.index())))
                            .small()
                            .label(format!("{}. {}", step.index() + 1, step.label()))
                            .when(done, |b| b.icon(IconName::Check))
                            .when(current, |b| b.primary())
                            .when(!current && done, |b| b.outline())
                            .when(!current && !done, |b| b.ghost())
                            .on_click(cx.listener(move |this, _, _, cx| this.go(step, cx)))
                    })),
            )
            .child(
                Button::new("onboarding-skip")
                    .small()
                    .ghost()
                    .label("Skip")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.leave(OnboardingEvent::Finish, cx);
                    })),
            )
            .into_any_element()
    }

    fn render_footer(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let prev = self.step.prev();
        let next = self.step.next();
        h_flex()
            .px_6()
            .py_3()
            .gap_3()
            .items_center()
            .border_t_1()
            .border_color(look.border)
            .child(
                Button::new("onboarding-back")
                    .small()
                    .outline()
                    .icon(IconName::ArrowLeft)
                    .label("Back")
                    .disabled(prev.is_none())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(step) = prev {
                            this.go(step, cx);
                        }
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(look.muted)
                    .text_center()
                    .child(format!(
                        "Step {} of {}",
                        self.step.index() + 1,
                        Step::ALL.len()
                    )),
            )
            .child(match next {
                Some(step) => Button::new("onboarding-next")
                    .small()
                    .primary()
                    .icon(IconName::ArrowRight)
                    .label("Next")
                    .on_click(cx.listener(move |this, _, _, cx| this.go(step, cx)))
                    .into_any_element(),
                // The last step has its own action buttons.
                None => div().w(px(72.)).into_any_element(),
            })
            .into_any_element()
    }

    // ----- Step 1: Welcome ---------------------------------------------------

    fn render_welcome(&self, look: &Look) -> AnyElement {
        v_flex()
            .gap_6()
            .child(
                v_flex()
                    .gap_2()
                    .items_center()
                    .pt_4()
                    .child(
                        img(theme::logo_image())
                            .size(px(72.))
                            .flex_none()
                            .rounded(px(16.)),
                    )
                    .child(
                        div()
                            .mt_2()
                            .text_2xl()
                            .font_semibold()
                            .child("Welcome to Tempa"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(look.secondary)
                            .text_center()
                            .child("Native Rust + GPUI workspace for multi-agent coding"),
                    ),
            )
            .child(
                v_flex()
                    .gap_3()
                    .children(FEATURES.iter().map(|&(icon, title, desc)| {
                        h_flex()
                            .p_4()
                            .gap_3()
                            .items_center()
                            .rounded(look.radius)
                            .border_1()
                            .border_color(look.border)
                            .bg(look.surface)
                            .child(icon_tile(look, icon))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(div().text_sm().font_semibold().child(title))
                                    .child(div().text_xs().text_color(look.secondary).child(desc)),
                            )
                    })),
            )
            .into_any_element()
    }

    // ----- Step 2: Look & Theme ----------------------------------------------

    fn render_look(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let dark = cx.theme().is_dark();
        let active = ThemePreset::from_id(&self.settings.theme_preset);

        let mode_buttons = h_flex()
            .gap_2()
            .child(
                Button::new("mode-light")
                    .small()
                    .icon(IconName::Sun)
                    .label("Light")
                    .when(!dark, |b| b.primary())
                    .when(dark, |b| b.outline())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.pick_mode(ThemeMode::Light, window, cx)
                    })),
            )
            .child(
                Button::new("mode-dark")
                    .small()
                    .icon(IconName::Moon)
                    .label("Dark")
                    .when(dark, |b| b.primary())
                    .when(!dark, |b| b.outline())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.pick_mode(ThemeMode::Dark, window, cx)
                    })),
            )
            .into_any_element();

        let presets = h_flex()
            .gap_3()
            .flex_wrap()
            .children(ThemePreset::all().iter().map(|&preset| {
                let selected = preset == active;
                let swatches = theme::swatches(preset);
                selectable(
                    SharedString::from(format!("preset-{}", preset.id())),
                    look,
                    selected,
                )
                .w(px(220.))
                .p_3()
                .gap_2()
                .flex()
                .flex_col()
                .on_click(
                    cx.listener(move |this, _, window, cx| this.pick_preset(preset, window, cx)),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .children(swatches.into_iter().map(|color| {
                            div()
                                .size(px(18.))
                                .rounded(px(999.))
                                .border_1()
                                .border_color(look.border)
                                .bg(color)
                        }))
                        .child(div().flex_1())
                        .when(selected, |d| {
                            d.child(Icon::new(IconName::Check).small().text_color(look.accent))
                        }),
                )
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(div().text_sm().font_medium().child(preset.label()))
                        .child(div().text_xs().text_color(look.muted).child(
                            if preset.default_mode().is_dark() {
                                "Dark"
                            } else {
                                "Light"
                            },
                        )),
                )
            }))
            .into_any_element();

        let font_sizes = h_flex()
            .gap_2()
            .children(FONT_SIZES.iter().map(|&size| {
                let selected = self.settings.font_size == size;
                Button::new(SharedString::from(format!("font-{size}")))
                    .small()
                    .label(format!("{size}px"))
                    .when(selected, |b| b.primary())
                    .when(!selected, |b| b.outline())
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_font_size(size, cx)))
            }))
            .into_any_element();

        v_flex()
            .gap_5()
            .child(section(
                look,
                "Color mode",
                Some("Dark-only presets such as Tempa Forge keep their own mode."),
                mode_buttons,
            ))
            .child(section(
                look,
                "Theme",
                Some("Applies instantly. Change it any time in Settings."),
                presets,
            ))
            .child(section(look, "Interface font size", None, font_sizes))
            .into_any_element()
    }

    // ----- Step 3: AI Agents & Safety ----------------------------------------

    fn render_agents(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let selected_id = self.settings.default_provider_id.as_deref();

        let agent_rows = v_flex()
            .gap_2()
            .children(self.agents.iter().map(|agent| {
                let selected = selected_id == Some(agent.id.as_str());
                let (text, color, bg) = if agent.offline {
                    ("Offline demo", look.muted, look.inset)
                } else if agent.available && agent.needs_account {
                    ("Sign in under Settings", look.muted, look.inset)
                } else if agent.available {
                    ("Installed", look.added, look.added_surface)
                } else {
                    ("Not found", look.faint, look.inset)
                };
                let cmd = if agent.launch.args.is_empty() {
                    agent.launch.program.clone()
                } else {
                    format!("{} {}", agent.launch.program, agent.launch.args.join(" "))
                };
                let id = agent.id.clone();
                selectable(
                    SharedString::from(format!("agent-{}", agent.id)),
                    look,
                    selected,
                )
                .p_3()
                .on_click(cx.listener(move |this, _, _, cx| this.pick_agent(id.clone(), cx)))
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(icon_tile(look, IconName::Bot))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(div().text_sm().font_medium().child(agent.label.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(look.mono.clone())
                                        .text_color(look.muted)
                                        .truncate()
                                        .child(cmd),
                                ),
                        )
                        .child(badge(text, color, bg))
                        .child(div().w(px(16.)).flex_none().when(selected, |d| {
                            d.child(Icon::new(IconName::Check).small().text_color(look.accent))
                        })),
                )
            }))
            .into_any_element();

        let agents_header = h_flex()
            .gap_2()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .gap_0p5()
                    .child(div().text_sm().font_semibold().child("Default agent"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(look.muted)
                            .child("Detected on this machine. Click one to use it for new chats."),
                    ),
            )
            .child(
                Button::new("agents-refresh")
                    .small()
                    .outline()
                    .icon(IconName::RefreshCw)
                    .label("Refresh")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.agents = this.engine.agents();
                        cx.notify();
                    })),
            )
            .into_any_element();

        let current_mode = self.settings.runtime_mode;
        let modes = v_flex()
            .gap_2()
            .children(RuntimeMode::ALL.iter().map(|&mode| {
                let selected = mode == current_mode;
                selectable(
                    SharedString::from(format!("runtime-{}", mode.id())),
                    look,
                    selected,
                )
                .px_3()
                .py_2()
                .on_click(cx.listener(move |this, _, _, cx| this.pick_runtime(mode, cx)))
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(div().text_sm().font_medium().child(mode.label()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(look.muted)
                                        .child(mode.description()),
                                ),
                        )
                        .child(div().w(px(16.)).flex_none().when(selected, |d| {
                            d.child(Icon::new(IconName::Check).small().text_color(look.accent))
                        })),
                )
            }))
            .into_any_element();

        v_flex()
            .gap_5()
            .child(v_flex().gap_2().child(agents_header).child(agent_rows))
            .child(section(
                look,
                "Default runtime mode",
                Some("How much an agent may do without asking you."),
                modes,
            ))
            .into_any_element()
    }

    // ----- Step 4: Shortcuts & Launch ----------------------------------------

    fn render_ready(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let shortcut_rows = v_flex()
            .gap_2()
            .children(SHORTCUTS.chunks(2).map(|pair| {
                h_flex().gap_2().children(pair.iter().map(|&(key, label)| {
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .px_3()
                        .py_2()
                        .gap_3()
                        .items_center()
                        .rounded(look.radius)
                        .border_1()
                        .border_color(look.border)
                        .bg(look.surface)
                        .child(keycap(look, key))
                        .child(div().text_sm().child(label))
                }))
            }))
            .into_any_element();

        let actions = v_flex()
            .gap_2()
            .child(
                Button::new("open-folder")
                    .primary()
                    .w_full()
                    .icon(IconName::FolderOpen)
                    .label("Open Project Folder…")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.leave(OnboardingEvent::OpenFolder, cx);
                    })),
            )
            .child(
                Button::new("open-demo")
                    .outline()
                    .w_full()
                    .icon(IconName::Play)
                    .label("Try Demo Project")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.leave(OnboardingEvent::OpenDemo, cx);
                    })),
            )
            .child(
                Button::new("finish")
                    .ghost()
                    .w_full()
                    .label("Start using Tempa")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.leave(OnboardingEvent::Finish, cx);
                    })),
            )
            .into_any_element();

        v_flex()
            .gap_5()
            .child(
                v_flex()
                    .gap_1()
                    .items_center()
                    .pt_2()
                    .child(icon_tile(look, IconName::Rocket))
                    .child(div().mt_1().text_xl().font_semibold().child("You're ready"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(look.secondary)
                            .child("Learn the shortcuts, then open a project."),
                    ),
            )
            .child(section(look, "Keyboard shortcuts", None, shortcut_rows))
            .child(actions)
            .into_any_element()
    }
}

impl Render for OnboardingView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = Look::new(cx);
        let body = match self.step {
            Step::Welcome => self.render_welcome(&look),
            Step::Look => self.render_look(&look, cx),
            Step::Agents => self.render_agents(&look, cx),
            Step::Ready => self.render_ready(&look, cx),
        };

        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(look.foreground)
            .child(self.render_top_bar(cx))
            .child(
                div()
                    .id("onboarding-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(760.))
                            .mx_auto()
                            .p_6()
                            .gap_4()
                            .child(body)
                            .when_some(self.notice.clone(), |d, notice| {
                                d.child(div().text_xs().text_color(look.removed).child(notice))
                            }),
                    ),
            )
            .child(self.render_footer(&look, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_navigate_within_bounds() {
        assert_eq!(Step::Welcome.prev(), None);
        assert_eq!(Step::Welcome.next(), Some(Step::Look));
        assert_eq!(Step::Ready.next(), None);
        assert_eq!(Step::Ready.prev(), Some(Step::Agents));
        for (ix, step) in Step::ALL.iter().enumerate() {
            assert_eq!(step.index(), ix);
        }
    }
}
