//! First-run onboarding: what Tempa is, how a task flows through it, the
//! permissions it asks for, signing in to providers, look, safety and the
//! first project. Every step has an animated illustration (see [`art`]) that
//! stays still when the system asks for reduced motion.
//!
//! Choices apply and persist live, so the user sees the app change as they
//! go. The wizard opens on first run and can be reopened from the command
//! palette or Settings → Storage & About.

mod access;
mod art;

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, ThemeMode,
    button::{Button, ButtonVariants as _},
    h_flex,
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context, Div, ElementId,
    Entity, EventEmitter, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Render, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, div, img, prelude::FluentBuilder as _, px,
};
use tempa_engine::{AgentChoice, AppSettings, Engine, RuntimeMode};

use crate::settings_view::{SettingsEvent, SettingsView};
use crate::theme::{self, ThemePreset};
use access::{FolderAccess, GUARDED_FOLDERS, TOOLS};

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
    /// A provider account was added, removed, switched or signed in.
    ProvidersChanged,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    Welcome,
    HowItWorks,
    Permissions,
    SignIn,
    Look,
    Safety,
    Ready,
}

impl Step {
    const ALL: [Step; 7] = [
        Self::Welcome,
        Self::HowItWorks,
        Self::Permissions,
        Self::SignIn,
        Self::Look,
        Self::Safety,
        Self::Ready,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Welcome => "Welcome",
            Self::HowItWorks => "How it works",
            Self::Permissions => "Permissions",
            Self::SignIn => "Sign in",
            Self::Look => "Look",
            Self::Safety => "Safety",
            Self::Ready => "Ready",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Welcome => IconName::Anvil,
            Self::HowItWorks => IconName::Workflow,
            Self::Permissions => IconName::ShieldCheck,
            Self::SignIn => IconName::KeyRound,
            Self::Look => IconName::Palette,
            Self::Safety => IconName::Shield,
            Self::Ready => IconName::Rocket,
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
        "Many agents, one workspace",
        "Run Claude Code, Antigravity, Codex, OpenCode or any ACP agent, and hand a thread from one to another.",
    ),
    (
        IconName::GitBranch,
        "Safe by default",
        "Each chat works in its own git worktree and branch, so your checkout stays clean until you merge.",
    ),
    (
        IconName::SquareTerminal,
        "Everything at hand",
        "Diffs, checkpoints, pull requests, a real terminal, a file explorer and memory anchored to your code.",
    ),
];

const GOOD_TO_KNOW: [(IconName, &str, &str); 4] = [
    (
        IconName::Plug,
        "Agents are apps you install",
        "Tempa starts the agent CLIs on your machine and talks to them over the Agent Client Protocol (ACP).",
    ),
    (
        IconName::GitBranch,
        "A worktree per chat",
        "Changes land on a tempa/… branch in a separate folder. Projects without git are edited in place.",
    ),
    (
        IconName::RotateCcw,
        "Checkpoints and review",
        "Tempa checkpoints the work, so you can read the diff, roll back or open a pull request.",
    ),
    (
        IconName::Brain,
        "Memory that follows the code",
        "Notes stick to the files and lines they describe and are offered to the agent when they matter.",
    ),
];

/// Colours and metrics shared by every card.
pub(crate) struct Look {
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
    warning: Hsla,
    warning_surface: Hsla,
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
            warning: palette.warning,
            warning_surface: palette.warning_surface,
            radius: theme.radius_lg,
            mono: theme.mono_font_family.clone(),
        }
    }
}

/// A clickable card: accent border and wash when selected, hover tint otherwise.
/// What to tell the user after a test notification, for this platform.
fn test_notification_status() -> &'static str {
    if cfg!(target_os = "macos") {
        "Sent. If macOS asks, choose Allow. Nothing showed up? Check Notification settings."
    } else if cfg!(windows) {
        "Sent. Nothing showed up? Check that notifications are on in Windows Settings."
    } else {
        "Sent. Nothing showed up? Tempa uses notify-send, from your distribution's libnotify package."
    }
}

/// The hint shown beside the test button where Tempa has no settings page to open.
fn other_platform_notification_hint() -> &'static str {
    if cfg!(windows) {
        "Shown as Windows toasts."
    } else {
        "Shown through notify-send on Linux."
    }
}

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

fn badge(text: impl Into<SharedString>, color: Hsla, bg: Hsla) -> Div {
    div()
        .flex_none()
        .px_2()
        .py_0p5()
        .rounded(px(999.))
        .text_xs()
        .font_medium()
        .text_color(color)
        .bg(bg)
        .child(text.into())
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

/// A bordered card whose rows are split by hairlines.
fn card(look: &Look, rows: Vec<AnyElement>) -> AnyElement {
    let border = look.border;
    v_flex()
        .rounded(look.radius)
        .border_1()
        .border_color(border)
        .bg(look.surface)
        .children(rows.into_iter().enumerate().map(|(ix, row)| {
            div()
                .when(ix > 0, |d| d.border_t_1().border_color(border))
                .child(row)
        }))
        .into_any_element()
}

/// A card row: icon, title and description, then `control`.
fn row(
    look: &Look,
    icon: IconName,
    title: impl Into<SharedString>,
    desc: impl Into<SharedString>,
    control: impl IntoElement,
) -> AnyElement {
    h_flex()
        .px_3()
        .py_2p5()
        .gap_3()
        .items_center()
        .child(icon_tile(look, icon))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(div().text_sm().font_medium().child(title.into()))
                .child(div().text_xs().text_color(look.muted).child(desc.into())),
        )
        .child(control)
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

/// A step's heading: animated icon, title and one line of context.
fn heading(look: &Look, step: Step, title: &'static str, subtitle: &'static str) -> AnyElement {
    h_flex()
        .gap_3()
        .items_center()
        .child(art::heading_icon(
            &format!("heading-{}", step.index()),
            look,
            step.icon(),
        ))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().text_xl().font_semibold().child(title))
                .child(div().text_sm().text_color(look.secondary).child(subtitle)),
        )
        .into_any_element()
}

/// Fades `child` in after `delay_ms`, so a list can arrive one item at a time.
fn stagger(key: ElementId, delay_ms: u64, child: impl IntoElement) -> impl IntoElement {
    div().relative().w_full().child(child).with_animations(
        key,
        vec![
            Animation::new(std::time::Duration::from_millis(delay_ms.max(1))),
            art::once(420),
        ],
        |d, ix, t| {
            let t = if ix == 0 { 0. } else { t };
            d.top(px(12. * (1. - t))).opacity(t)
        },
    )
}

/// The first-run wizard.
pub struct OnboardingView {
    engine: Engine,
    step: Step,
    settings: AppSettings,
    agents: Vec<AgentChoice>,
    /// Error text, shown in the error colour.
    notice: Option<SharedString>,
    /// Neutral confirmation text.
    status: Option<SharedString>,
    /// Access to each of [`GUARDED_FOLDERS`], in that order.
    folders: Vec<FolderAccess>,
    /// Folder requests in flight; dropping one cancels its result.
    folder_tasks: Vec<Task<()>>,
    /// Each of [`TOOLS`]: `None` while looking, then where it was found.
    tools: Vec<Option<Option<PathBuf>>>,
    _tools_task: Task<()>,
    /// The provider sign-in, shared with Settings → Providers. Built when
    /// the sign-in step first opens.
    sign_in: Option<(Entity<SettingsView>, Subscription)>,
}

impl EventEmitter<OnboardingEvent> for OnboardingView {}

impl OnboardingView {
    pub fn new(engine: Engine, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = engine.settings().unwrap_or_default();
        let agents = engine.agents();
        let tools_task = cx.spawn(async move |this, cx| {
            let found: Vec<Option<PathBuf>> = cx
                .background_spawn(async { TOOLS.iter().map(access::find_tool).collect() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.tools = found.into_iter().map(Some).collect();
                cx.notify();
            });
        });
        Self {
            engine,
            step: Step::Welcome,
            settings,
            agents,
            notice: None,
            status: None,
            folders: vec![FolderAccess::NotAsked; GUARDED_FOLDERS.len()],
            folder_tasks: Vec::new(),
            tools: vec![None; TOOLS.len()],
            _tools_task: tools_task,
            sign_in: None,
        }
    }

    fn go(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        self.step = step;
        self.status = None;
        if matches!(step, Step::SignIn | Step::Safety) {
            self.agents = self.engine.agents();
        }
        if step == Step::SignIn && self.sign_in.is_none() {
            let view = cx.new(|cx| SettingsView::sign_in_panel(self.engine.clone(), window, cx));
            let subscription = cx.subscribe(&view, |this, _, event: &SettingsEvent, cx| {
                match event {
                    SettingsEvent::ProvidersChanged => {
                        this.agents = this.engine.agents();
                        cx.emit(OnboardingEvent::ProvidersChanged);
                    }
                    SettingsEvent::SettingsChanged(settings) => {
                        this.settings = (**settings).clone();
                        cx.emit(OnboardingEvent::SettingsChanged(settings.clone()));
                    }
                    _ => {}
                }
                cx.notify();
            });
            self.sign_in = Some((view, subscription));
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
        // Another view may have changed settings meanwhile; keep its changes.
        if let Ok(latest) = self.engine.settings() {
            self.settings = AppSettings {
                theme_preset: self.settings.theme_preset.clone(),
                dark_mode: self.settings.dark_mode,
                font_size: self.settings.font_size,
                default_provider_id: self.settings.default_provider_id.clone(),
                runtime_mode: self.settings.runtime_mode,
                desktop_notifications: self.settings.desktop_notifications,
                notification_sound: self.settings.notification_sound,
                ..latest
            };
        }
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

    fn set_notifications(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.desktop_notifications = on;
        self.save(cx);
    }

    fn set_sound(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.notification_sound = on;
        self.save(cx);
    }

    /// Sends a notification the same way finished turns do, so macOS asks
    /// for permission now instead of in the middle of a task.
    fn test_notification(&mut self, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.background_spawn(async move {
            engine.notify_desktop(
                "Tempa",
                "Notifications are on. You'll hear from Tempa when an agent finishes or needs you.",
            )
        })
        .detach();
        self.status = Some(test_notification_status().into());
        cx.notify();
    }

    /// Reads guarded folder `ix`, which makes macOS show its consent prompt
    /// the first time.
    fn request_folder(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(dir) = GUARDED_FOLDERS
            .get(ix)
            .and_then(|folder| access::home_folder(folder.name))
        else {
            return;
        };
        self.folders[ix] = FolderAccess::Asking;
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { access::request_folder(&dir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.folders[ix] = result;
                cx.notify();
            });
        });
        self.folder_tasks.push(task);
        cx.notify();
    }

    // ----- Chrome ------------------------------------------------------------

    fn render_stepper(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let current_ix = self.step.index();
        let dot = 30.;
        h_flex()
            .flex_1()
            .min_w_0()
            .justify_center()
            .items_start()
            .children(Step::ALL.iter().map(|&step| {
                let ix = step.index();
                let current = ix == current_ix;
                let done = ix < current_ix;
                let marker = div()
                    .relative()
                    .flex()
                    .flex_none()
                    .size(px(dot))
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(if current || done {
                        look.accent
                    } else {
                        look.border
                    })
                    .bg(if done {
                        look.accent
                    } else if current {
                        look.accent_surface
                    } else {
                        look.surface
                    })
                    .when(current, |d| {
                        d.child(art::step_pulse("step-pulse", look.accent, dot))
                            .child(Icon::new(step.icon()).size(px(14.)).text_color(look.accent))
                    })
                    .when(done, |d| {
                        d.child(art::pop_check(
                            SharedString::from(format!("step-done-{ix}")).into(),
                            cx.theme().primary_foreground,
                            14.,
                        ))
                    })
                    .when(!current && !done, |d| {
                        d.child(Icon::new(step.icon()).size(px(14.)).text_color(look.faint))
                    });
                let connector = (ix + 1 < Step::ALL.len()).then(|| {
                    div()
                        .mt(px(dot / 2.))
                        .w(px(18.))
                        .h(px(2.))
                        .rounded(px(1.))
                        .bg(if done { look.accent } else { look.border })
                });
                h_flex()
                    .items_start()
                    .child(
                        v_flex()
                            .id(SharedString::from(format!("step-{ix}")))
                            .w(px(78.))
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .on_click(
                                cx.listener(move |this, _, window, cx| this.go(step, window, cx)),
                            )
                            .child(marker)
                            .child(
                                div()
                                    .text_xs()
                                    .whitespace_nowrap()
                                    .when(current, |d| d.font_semibold())
                                    .text_color(if current { look.foreground } else { look.muted })
                                    .child(step.label()),
                            ),
                    )
                    .children(connector)
            }))
            .into_any_element()
    }

    fn render_top_bar(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .px_6()
            .pt_4()
            .pb_3()
            .gap_3()
            .items_center()
            .child(
                h_flex()
                    .w(px(120.))
                    .flex_none()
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
            .child(self.render_stepper(look, cx))
            .child(
                h_flex().w(px(120.)).flex_none().justify_end().child(
                    Button::new("onboarding-skip")
                        .small()
                        .ghost()
                        .label("Skip setup")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.leave(OnboardingEvent::Finish, cx);
                        })),
                ),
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
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(step) = prev {
                            this.go(step, window, cx);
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
                        "Step {} of {} · You can reopen this from the command palette",
                        self.step.index() + 1,
                        Step::ALL.len()
                    )),
            )
            .child(match next {
                Some(step) => Button::new("onboarding-next")
                    .small()
                    .primary()
                    .icon(IconName::ArrowRight)
                    .label(if self.step == Step::Welcome {
                        "Get started"
                    } else {
                        "Next"
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.go(step, window, cx)))
                    .into_any_element(),
                // The last step has its own action buttons.
                None => div().w(px(72.)).into_any_element(),
            })
            .into_any_element()
    }

    // ----- Step 1: Welcome ---------------------------------------------------

    fn render_welcome(&self, look: &Look) -> AnyElement {
        v_flex()
            .gap_5()
            .items_center()
            .child(art::forge(look))
            .child(
                v_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_2xl()
                            .font_semibold()
                            .child("Welcome to Tempa"),
                    )
                    .child(
                        div()
                            .max_w(px(560.))
                            .text_sm()
                            .text_color(look.secondary)
                            .text_center()
                            .child(
                                "A native workspace where AI coding agents work on your code \
                                 side by side, each in its own git worktree, while you stay in charge.",
                            ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_stretch()
                    .children(FEATURES.iter().enumerate().map(|(ix, &(icon, title, desc))| {
                        div().flex_1().min_w_0().child(stagger(
                            SharedString::from(format!("feature-{ix}")).into(),
                            150 + 120 * ix as u64,
                            v_flex()
                                .h_full()
                                .p_4()
                                .gap_2()
                                .rounded(look.radius)
                                .border_1()
                                .border_color(look.border)
                                .bg(look.surface)
                                .child(icon_tile(look, icon))
                                .child(div().text_sm().font_semibold().child(title))
                                .child(div().text_xs().text_color(look.secondary).child(desc)),
                        ))
                    })),
            )
            .into_any_element()
    }

    // ----- Step 2: How it works ----------------------------------------------

    fn render_how(&self, look: &Look) -> AnyElement {
        v_flex()
            .gap_5()
            .child(heading(
                look,
                Step::HowItWorks,
                "How Tempa works",
                "You ask, an agent does the work somewhere safe, and nothing reaches your branch until you say so.",
            ))
            .child(div().flex().justify_center().child(art::pipeline(look)))
            .child(
                v_flex()
                    .gap_2()
                    .children(GOOD_TO_KNOW.chunks(2).enumerate().map(|(r, pair)| {
                        h_flex().gap_2().children(pair.iter().enumerate().map(
                            move |(c, &(icon, title, desc))| {
                                let ix = r * 2 + c;
                                div().flex_1().min_w_0().child(stagger(
                                    SharedString::from(format!("know-{ix}")).into(),
                                    200 + 90 * ix as u64,
                                    h_flex()
                                        .p_3()
                                        .gap_3()
                                        .items_start()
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
                                                .child(
                                                    div().text_sm().font_semibold().child(title),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(look.secondary)
                                                        .child(desc),
                                                ),
                                        ),
                                ))
                            },
                        ))
                    })),
            )
            .into_any_element()
    }

    // ----- Step 3: Permissions -----------------------------------------------

    fn render_permissions(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let mac = cfg!(target_os = "macos");
        let s = &self.settings;

        let notify_switch = Switch::new("onboarding-notify")
            .checked(s.desktop_notifications)
            .on_click(cx.listener(|this, on: &bool, _, cx| this.set_notifications(*on, cx)));
        let sound_switch = Switch::new("onboarding-sound")
            .checked(s.notification_sound)
            .disabled(!s.desktop_notifications)
            .on_click(cx.listener(|this, on: &bool, _, cx| this.set_sound(*on, cx)));
        let notify_actions = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .child(
                Button::new("onboarding-notify-test")
                    .small()
                    .outline()
                    .icon(IconName::BellRing)
                    .label("Send a test notification")
                    .disabled(!s.desktop_notifications)
                    .on_click(cx.listener(|this, _, _, cx| this.test_notification(cx))),
            )
            .when(mac, |d| {
                d.child(
                    Button::new("onboarding-notify-settings")
                        .small()
                        .ghost()
                        .icon(IconName::ExternalLink)
                        .label("Notification settings")
                        .on_click(|_, _, cx| cx.open_url(access::NOTIFICATIONS_URL)),
                )
            })
            .when(!mac, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(look.muted)
                        .child(other_platform_notification_hint()),
                )
            })
            .into_any_element();
        let notifications = card(
            look,
            vec![
                row(
                    look,
                    IconName::Bell,
                    "Desktop notifications",
                    "Tells you when an agent finishes or needs your approval while you're in another app.",
                    notify_switch,
                ),
                row(
                    look,
                    IconName::Volume2,
                    "Play a sound",
                    "A short chime with each notification.",
                    sound_switch,
                ),
                notify_actions,
            ],
        );

        let folder_rows = GUARDED_FOLDERS
            .iter()
            .enumerate()
            .map(|(ix, folder)| {
                let state = &self.folders[ix];
                let (color, bg) = match state {
                    FolderAccess::Allowed => (look.added, look.added_surface),
                    FolderAccess::Blocked | FolderAccess::Failed(_) => {
                        (look.warning, look.warning_surface)
                    }
                    _ => (look.muted, look.inset),
                };
                let status = h_flex()
                    .gap_2()
                    .items_center()
                    .when(*state == FolderAccess::Asking, |d| {
                        d.child(art::busy_dot(
                            SharedString::from(format!("folder-busy-{ix}")).into(),
                            look.accent,
                        ))
                    })
                    .child(badge(state.label().to_owned(), color, bg));
                let action = match state {
                    FolderAccess::NotAsked | FolderAccess::Failed(_) => Some(
                        Button::new(SharedString::from(format!("folder-allow-{ix}")))
                            .small()
                            .outline()
                            .label("Allow")
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.request_folder(ix, cx)),
                            )
                            .into_any_element(),
                    ),
                    FolderAccess::Blocked if mac => Some(
                        Button::new(SharedString::from(format!("folder-settings-{ix}")))
                            .small()
                            .outline()
                            .icon(IconName::ExternalLink)
                            .label("Open Settings")
                            .on_click(|_, _, cx| cx.open_url(access::FILES_AND_FOLDERS_URL))
                            .into_any_element(),
                    ),
                    _ => None,
                };
                let desc = match state {
                    FolderAccess::Failed(error) => error.clone(),
                    FolderAccess::Blocked => {
                        "Turn Tempa on under Privacy & Security → Files and Folders.".to_owned()
                    }
                    _ => format!("~/{}", folder.name),
                };
                row(
                    look,
                    folder.icon,
                    folder.name,
                    desc,
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(status)
                        .children(action),
                )
            })
            .collect();

        let tool_rows = TOOLS
            .iter()
            .enumerate()
            .map(|(ix, tool)| {
                let found = self.tools.get(ix).cloned().flatten().flatten();
                let checking = self.tools.get(ix).is_none_or(Option::is_none);
                let (label, color, bg) = match (&found, checking) {
                    (_, true) => ("Looking…", look.muted, look.inset),
                    (Some(_), _) => ("Found", look.added, look.added_surface),
                    (None, _) if tool.required => ("Needed", look.removed, look.warning_surface),
                    (None, _) => ("Optional", look.muted, look.inset),
                };
                let desc = match (&found, checking) {
                    (Some(path), _) => format!("{} · {}", tool.purpose, path.display()),
                    (None, false) => format!("{} · Install: {}", tool.purpose, tool.install),
                    _ => tool.purpose.to_owned(),
                };
                row(
                    look,
                    if tool.program == "git" {
                        IconName::GitBranch
                    } else {
                        IconName::Github
                    },
                    tool.label,
                    desc,
                    h_flex()
                        .gap_2()
                        .items_center()
                        .when(checking, |d| {
                            d.child(art::busy_dot(
                                SharedString::from(format!("tool-busy-{ix}")).into(),
                                look.accent,
                            ))
                        })
                        .child(badge(label, color, bg)),
                )
            })
            .collect();

        v_flex()
            .gap_5()
            .child(heading(
                look,
                Step::Permissions,
                "A few permissions",
                "Tempa asks for very little. Here is what it uses and why; you can change all of it later.",
            ))
            .child(div().flex().justify_center().child(art::shield(look)))
            .child(section(
                look,
                "Notifications",
                Some("Optional, but handy when an agent runs for a while."),
                notifications,
            ))
            .child(section(
                look,
                "Project folders",
                Some(if mac {
                    "macOS asks once before an app reads Desktop, Documents or Downloads. If your code lives there, allow it now so agents and git aren't interrupted."
                } else {
                    "Checks that Tempa can read the folders your projects usually live in."
                }),
                card(look, folder_rows),
            ))
            .child(section(
                look,
                "Command-line tools",
                Some("Found through your login shell, the same way agents see them."),
                card(look, tool_rows),
            ))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(look.muted)
                    .child(Icon::new(IconName::Info).size(px(14.)))
                    .child(
                        "Agents run as you, with your user's permissions. Tempa never asks for an administrator password.",
                    ),
            )
            .into_any_element()
    }

    // ----- Step 4: Sign in ---------------------------------------------------

    fn render_sign_in(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let selected_id = self.settings.default_provider_id.as_deref();
        let chips = h_flex()
            .gap_2()
            .flex_wrap()
            .children(self.agents.iter().filter(|a| a.available).map(|agent| {
                let selected = selected_id == Some(agent.id.as_str());
                let id = agent.id.clone();
                let note = if agent.offline {
                    Some("demo")
                } else if agent.needs_account {
                    Some("needs an account")
                } else {
                    None
                };
                selectable(
                    SharedString::from(format!("default-agent-{}", agent.id)),
                    look,
                    selected,
                )
                .px_3()
                .py_1p5()
                .flex()
                .items_center()
                .gap_2()
                .on_click(cx.listener(move |this, _, _, cx| this.pick_agent(id.clone(), cx)))
                .child(
                    Icon::new(if selected {
                        IconName::CircleCheck
                    } else {
                        IconName::Bot
                    })
                    .size(px(14.))
                    .text_color(if selected {
                        look.accent
                    } else {
                        look.muted
                    }),
                )
                .child(div().text_sm().child(agent.label.clone()))
                .when_some(note, |d, note| {
                    d.child(div().text_xs().text_color(look.muted).child(note))
                })
            }))
            .into_any_element();

        v_flex()
            .gap_5()
            .child(heading(
                look,
                Step::SignIn,
                "Sign in to your agents",
                "Claude Code and Antigravity run on accounts that belong to Tempa, separate from your terminal login. Add one and sign in below.",
            ))
            .child(div().flex().justify_center().child(art::keys(look)))
            .children(self.sign_in.as_ref().map(|(view, _)| view.clone()))
            .child(section(
                look,
                "Default agent for new chats",
                Some("You can pick a different one in any chat."),
                chips,
            ))
            .child(
                v_flex()
                    .gap_1()
                    .text_xs()
                    .text_color(look.muted)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(IconName::Info).size(px(14.)))
                            .child(
                                "Other agents, such as Codex and OpenCode, use the login you already have in your terminal.",
                            ),
                    )
                    .when(cfg!(target_os = "macos"), |d| {
                        d.child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(Icon::new(IconName::KeyRound).size(px(14.)))
                                .child(
                                    "Claude Code keeps each account's sign-in in your Keychain. If macOS asks, allow it.",
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    // ----- Step 5: Look ------------------------------------------------------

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
            .child(heading(
                look,
                Step::Look,
                "Make it yours",
                "Everything applies instantly. Tempa Forge is the house theme.",
            ))
            .child(section(
                look,
                "Color mode",
                Some("Dark-only presets such as Tempa Forge keep their own mode."),
                mode_buttons,
            ))
            .child(section(
                look,
                "Theme",
                Some("Change it any time in Settings → Appearance."),
                presets,
            ))
            .child(section(look, "Interface font size", None, font_sizes))
            .into_any_element()
    }

    // ----- Step 6: Safety ----------------------------------------------------

    fn render_safety(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let current_mode = self.settings.runtime_mode;
        let modes = v_flex()
            .gap_2()
            .children(RuntimeMode::ALL.iter().enumerate().map(|(ix, &mode)| {
                let selected = mode == current_mode;
                let icon = match mode {
                    RuntimeMode::ApprovalRequired => IconName::Hand,
                    RuntimeMode::AutoAcceptEdits => IconName::FilePen,
                    RuntimeMode::Auto => IconName::WandSparkles,
                    RuntimeMode::FullAccess => IconName::Zap,
                };
                stagger(
                    SharedString::from(format!("mode-{ix}")).into(),
                    80 + 70 * ix as u64,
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
                            .child(icon_tile(look, icon))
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
                            .when(mode == RuntimeMode::FullAccess, |d| {
                                d.child(badge("Use with care", look.warning, look.warning_surface))
                            })
                            .child(div().w(px(16.)).flex_none().when(selected, |d| {
                                d.child(Icon::new(IconName::Check).small().text_color(look.accent))
                            })),
                    ),
                )
            }))
            .into_any_element();

        v_flex()
            .gap_5()
            .child(heading(
                look,
                Step::Safety,
                "How much may agents do on their own?",
                "This is the default for new chats. You can switch it per chat from the composer at any time.",
            ))
            .child(modes)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(look.muted)
                    .child(Icon::new(IconName::Info).size(px(14.)))
                    .child(
                        "Whatever you pick, work stays in the chat's worktree and checkpoints let you roll it back.",
                    ),
            )
            .into_any_element()
    }

    // ----- Step 7: Ready -----------------------------------------------------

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

        let actions = h_flex()
            .gap_2()
            .child(
                Button::new("open-folder")
                    .primary()
                    .flex_1()
                    .icon(IconName::FolderOpen)
                    .label("Open Project Folder…")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.leave(OnboardingEvent::OpenFolder, cx);
                    })),
            )
            .child(
                Button::new("open-demo")
                    .outline()
                    .flex_1()
                    .icon(IconName::Play)
                    .label("Try the Demo Project")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.leave(OnboardingEvent::OpenDemo, cx);
                    })),
            )
            .child(
                Button::new("finish")
                    .ghost()
                    .label("Start using Tempa")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.leave(OnboardingEvent::Finish, cx);
                    })),
            )
            .into_any_element();

        v_flex()
            .gap_5()
            .items_center()
            .child(art::launch(look))
            .child(
                v_flex()
                    .gap_1()
                    .items_center()
                    .child(div().text_2xl().font_semibold().child("You're ready"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(look.secondary)
                            .child("Open a project, or try the offline demo agent first. No account needed for the demo."),
                    ),
            )
            .child(div().w_full().child(actions))
            .child(
                div()
                    .w_full()
                    .child(section(look, "Keyboard shortcuts", None, shortcut_rows)),
            )
            .into_any_element()
    }
}

impl Render for OnboardingView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = Look::new(cx);
        let body = match self.step {
            Step::Welcome => self.render_welcome(&look),
            Step::HowItWorks => self.render_how(&look),
            Step::Permissions => self.render_permissions(&look, cx),
            Step::SignIn => self.render_sign_in(&look, cx),
            Step::Look => self.render_look(&look, cx),
            Step::Safety => self.render_safety(&look, cx),
            Step::Ready => self.render_ready(&look, cx),
        };
        let step_ix = self.step.index();

        v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(look.foreground)
            .child(self.render_top_bar(&look, cx))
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
                            .px_6()
                            .py_4()
                            .gap_4()
                            .when_some(self.notice.clone(), |d, notice| {
                                d.child(div().text_xs().text_color(look.removed).child(notice))
                            })
                            .when_some(self.status.clone(), |d, status| {
                                d.child(div().text_xs().text_color(look.muted).child(status))
                            })
                            .child(art::enter(
                                SharedString::from(format!("enter-{step_ix}")).into(),
                                body,
                            )),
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
        assert_eq!(Step::Welcome.next(), Some(Step::HowItWorks));
        assert_eq!(Step::Ready.next(), None);
        assert_eq!(Step::Ready.prev(), Some(Step::Safety));
        for (ix, step) in Step::ALL.iter().enumerate() {
            assert_eq!(step.index(), ix);
            assert!(!step.label().is_empty());
        }
    }

    #[test]
    fn sign_in_comes_after_permissions_and_before_safety() {
        let order = |s: Step| s.index();
        assert!(order(Step::Permissions) < order(Step::SignIn));
        assert!(order(Step::SignIn) < order(Step::Safety));
    }
}
