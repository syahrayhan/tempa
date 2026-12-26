//! The Welcome page: the agents on this computer, the projects their histories
//! name and the first-run preferences. Nothing is installed, signed in or read
//! before a press.

mod access;
mod agents;
mod art;
mod projects;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
    button::ButtonVariants as _, h_flex, switch::Switch, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use perihelion_engine::{AgentChoice, AppSettings, Engine, RuntimeMode};

use crate::motion::Button;
use crate::settings_view::{AccountStatus, SettingsEvent, SettingsView};
use crate::theme;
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
    /// The sign-in panel moved or probed a sign-in.
    AccountStatusChanged(AccountStatus),
    /// Projects and their conversations were imported.
    ProjectsImported,
}

type Env = dyn Fn(&str) -> Option<String> + Send + Sync;

/// Where the page looks on this computer; tests point it at temporary folders
/// and fake installers.
struct Computer {
    home: Option<PathBuf>,
    var: Arc<Env>,
    install: Arc<agents::Installer>,
}

impl Computer {
    fn this_one() -> Self {
        Self {
            home: std::env::home_dir(),
            var: Arc::new(|name| std::env::var(name).ok()),
            install: Arc::new(|command, cancel, progress| {
                perihelion_acp::provider_release::run_update(command, true, cancel, progress)
            }),
        }
    }
}

struct Look {
    secondary: Hsla,
    muted: Hsla,
    border: Hsla,
    surface: Hsla,
    inset: Hsla,
    accent: Hsla,
    accent_surface: Hsla,
    added: Hsla,
    added_surface: Hsla,
    error: Hsla,
    warning: Hsla,
    warning_surface: Hsla,
    radius: Pixels,
}

impl Look {
    fn new(cx: &App) -> Self {
        let palette = theme::palette(cx);
        let theme = cx.theme();
        Self {
            secondary: palette.text_secondary,
            muted: theme.muted_foreground,
            border: theme.border,
            surface: palette.surface,
            inset: palette.inset,
            accent: palette.accent,
            accent_surface: palette.accent_surface,
            added: palette.added,
            added_surface: palette.added_surface,
            error: theme.danger,
            warning: palette.warning,
            warning_surface: palette.warning_surface,
            radius: crate::theme::layout::radius_lg(),
        }
    }
}

/// What to tell the user after a test notification, for this platform.
fn test_notification_status() -> &'static str {
    if cfg!(target_os = "macos") {
        "Sent. If macOS asks, choose Allow. Nothing showed up? Check Notification settings."
    } else if cfg!(windows) {
        "Sent. Nothing showed up? Check that notifications are on in Windows Settings."
    } else {
        "Sent. Nothing showed up? Perihelion uses notify-send, from your distribution's libnotify package."
    }
}

/// The hint shown beside the test button where Perihelion has no settings page to open.
fn other_platform_notification_hint() -> &'static str {
    if cfg!(windows) {
        "Shown as Windows toasts."
    } else {
        "Shown through notify-send on Linux."
    }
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

fn muted(look: &Look, text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(look.muted).child(text.into())
}

fn chevron(open: bool) -> IconName {
    if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    }
}

/// T3 Code's Welcome sections: the name on the left, its rows beside it.
fn labelled(title: &'static str, body: AnyElement) -> AnyElement {
    h_flex()
        .items_start()
        .gap_4()
        .child(
            div()
                .w(px(72.))
                .flex_none()
                .pt_2()
                .text_sm()
                .font_semibold()
                .child(title),
        )
        .child(div().flex_1().min_w_0().child(body))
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

/// The Welcome page.
pub struct OnboardingView {
    engine: Engine,
    computer: Computer,
    show_access: bool,
    animate_mark: bool,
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
    /// The provider sign-in, shared with Settings → Providers.
    panel: Option<(Entity<SettingsView>, [Subscription; 2])>,
    setup: agents::Setup,
    projects: projects::Projects,
    /// "Also show my usage stats from these agents".
    include_usage: bool,
    #[cfg(test)]
    skip_provider_probes: bool,
    /// Stands in for the panel's agents when probes are skipped.
    #[cfg(test)]
    test_agents: Vec<crate::settings_view::WelcomeAgent>,
}

impl EventEmitter<OnboardingEvent> for OnboardingView {}

impl OnboardingView {
    pub fn new(engine: Engine, window: &mut Window, cx: &mut Context<Self>) -> Self {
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
        // Deferred, so a test can turn the probes off first.
        cx.defer_in(window, Self::look_around);
        Self {
            engine,
            computer: Computer::this_one(),
            show_access: false,
            animate_mark: true,
            settings,
            agents,
            notice: None,
            status: None,
            folders: vec![FolderAccess::NotAsked; GUARDED_FOLDERS.len()],
            folder_tasks: Vec::new(),
            tools: vec![None; TOOLS.len()],
            _tools_task: tools_task,
            panel: None,
            setup: Default::default(),
            projects: Default::default(),
            include_usage: true,
            #[cfg(test)]
            skip_provider_probes: false,
            #[cfg(test)]
            test_agents: Vec::new(),
        }
    }

    /// Asks the installed CLIs about their logins and whether `perihelion` can be
    /// put on `PATH`.
    fn look_around(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_probe_providers() {
            return;
        }
        let panel = cx.new(|cx| SettingsView::sign_in_panel(self.engine.clone(), window, cx));
        self.attach_panel(panel, window, cx);
        let Some(home) = self.computer.home.clone() else {
            return;
        };
        let var = self.computer.var.clone();
        cx.spawn(async move |this, cx| {
            let plan = cx
                .background_spawn(async move {
                    // An AppImage runs from a folder that is gone once it quits.
                    let exe = var("APPIMAGE")
                        .map(PathBuf::from)
                        .or_else(|| std::env::current_exe().ok())?;
                    perihelion_engine::CliPath::plan(
                        &exe,
                        &home,
                        perihelion_acp::login_path(),
                        &|name| var(name),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.setup.path = plan;
                cx.notify();
            });
        })
        .detach();
    }

    fn attach_panel(
        &mut self,
        panel: Entity<SettingsView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let events = cx.subscribe(&panel, |this, _, event: &SettingsEvent, cx| {
            this.on_sign_in_event(event, cx)
        });
        let changes = cx.observe_in(&panel, window, |this, _, window, cx| {
            this.advance(cx);
            this.begin_sign_in(window, cx);
            cx.notify();
        });
        self.panel = Some((panel, [events, changes]));
    }

    /// For the workspace's tests: a sign-in panel that probes nothing, the row
    /// of `id` open as "Set up" opens it, and its install, which only ends.
    #[cfg(test)]
    pub(crate) fn fake_set_up(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SettingsView> {
        self.skip_provider_probes = true;
        self.computer.home = None;
        self.computer.install = Arc::new(|_, _, _| Ok(()));
        let panel = cx.new(|cx| SettingsView::test_sign_in_panel(self.engine.clone(), window, cx));
        self.attach_panel(panel.clone(), window, cx);
        self.open_row(id, cx);
        self.queue_install(id, cx);
        panel
    }

    /// For the workspace's tests: no probes, and an install that only ends.
    #[cfg(test)]
    pub(crate) fn fake_install(&mut self, cx: &mut Context<Self>) {
        self.skip_provider_probes = true;
        self.computer.home = None;
        self.computer.install = Arc::new(|_, _, _| Ok(()));
        self.queue_install("codex", cx);
    }

    pub(crate) fn on_sign_in_event(&mut self, event: &SettingsEvent, cx: &mut Context<Self>) {
        match event {
            SettingsEvent::ProvidersChanged => {
                self.agents = self.engine.agents();
                cx.emit(OnboardingEvent::ProvidersChanged);
            }
            SettingsEvent::SettingsChanged(settings) => {
                self.settings = (**settings).clone();
                cx.emit(OnboardingEvent::SettingsChanged(settings.clone()));
            }
            SettingsEvent::AccountStatusChanged(status) => {
                cx.emit(OnboardingEvent::AccountStatusChanged(status.clone()));
            }
            _ => {}
        }
        cx.notify();
    }

    fn can_probe_providers(&self) -> bool {
        #[cfg(test)]
        {
            !self.skip_provider_probes
        }
        #[cfg(not(test))]
        {
            true
        }
    }

    fn publish_settings(
        &mut self,
        result: perihelion_engine::Result<AppSettings>,
        cx: &mut Context<Self>,
    ) -> bool {
        match result {
            Ok(settings) => {
                self.notice = None;
                self.settings = settings;
                cx.emit(OnboardingEvent::SettingsChanged(Box::new(
                    self.settings.clone(),
                )));
                cx.notify();
                true
            }
            Err(error) => {
                self.notice = Some(format!("Couldn’t save settings: {error}").into());
                cx.notify();
                false
            }
        }
    }

    fn change_settings(&mut self, f: impl FnOnce(&mut AppSettings), cx: &mut Context<Self>) {
        // Only the field just changed belongs to this view. Keep concurrent preferences.
        let result = self.engine.update_settings(f);
        self.publish_settings(result, cx);
    }

    fn leave(&mut self, event: OnboardingEvent, cx: &mut Context<Self>) {
        if self.publish_settings(self.engine.complete_onboarding(), cx) {
            cx.emit(event);
        }
    }

    fn pick_agent(&mut self, id: String, cx: &mut Context<Self>) {
        self.change_settings(|s| s.default_provider_id = Some(id), cx);
    }

    fn pick_runtime(&mut self, mode: RuntimeMode, cx: &mut Context<Self>) {
        self.change_settings(|s| s.runtime_mode = mode, cx);
    }

    fn set_notifications(&mut self, on: bool, cx: &mut Context<Self>) {
        self.change_settings(|s| s.desktop_notifications = on, cx);
    }

    fn set_sound(&mut self, on: bool, cx: &mut Context<Self>) {
        self.change_settings(|s| s.notification_sound = on, cx);
    }

    /// Sends a notification the same way finished turns do, so macOS asks
    /// for permission now instead of in the middle of a task.
    fn test_notification(&mut self, cx: &mut Context<Self>) {
        crate::notify_desktop(
            cx,
            &self.engine,
            "Perihelion",
            "Notifications are on. You'll hear from Perihelion when an agent finishes or needs you.",
            self.settings.notification_sound,
        );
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

    fn render_access(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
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
                    "Know when a task finishes or needs approval.",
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
                let status = h_flex().gap_2().items_center().child(badge(
                    state.label().to_owned(),
                    color,
                    bg,
                ));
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
                        "Turn Perihelion on under Privacy & Security → Files and Folders."
                            .to_owned()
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
                    (None, _) if tool.required => ("Needed", look.error, look.warning_surface),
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
                        .child(badge(label, color, bg)),
                )
            })
            .collect();

        v_flex()
            .gap_4()
            .child(self.render_approvals(look, cx))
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
                    "Only select Allow for folders you use. macOS handles the permission prompt."
                } else {
                    "Checks that Perihelion can read the folders your projects usually live in."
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
                        "Agents run with your user permissions. Perihelion never asks for an administrator password.",
                    ),
            )
            .into_any_element()
    }

    fn header(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .px_6()
            .py_3()
            .justify_end()
            .items_center()
            .border_b_1()
            .border_color(look.border)
            .child(
                Button::new("onboarding-skip")
                    .ghost()
                    .small()
                    .label("Skip setup")
                    .disabled(self.importing())
                    .on_click(
                        cx.listener(|this, _, _, cx| this.leave(OnboardingEvent::Finish, cx)),
                    ),
            )
            .into_any_element()
    }

    /// Open a folder or the demo on the left, T3 Code's start buttons on the
    /// right.
    fn footer(&self, ready: bool, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let importing = self.importing();
        let selected = self.selected_projects();
        let start = match selected {
            _ if importing => "Importing…".to_owned(),
            0 => "Start".to_owned(),
            1 => "Import 1 project and start".to_owned(),
            n => format!("Import {n} projects and start"),
        };
        h_flex()
            .w_full()
            .max_w(px(780.))
            .mx_auto()
            .px_6()
            .py_3()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(
                Button::new("open-folder")
                    .outline()
                    .icon(IconName::FolderOpen)
                    .label("Open a project…")
                    .disabled(importing)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.leave(OnboardingEvent::OpenFolder, cx)),
                    ),
            )
            .child(
                Button::new("open-demo")
                    .ghost()
                    .icon(IconName::Play)
                    .label("Try offline demo")
                    .disabled(importing)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.leave(OnboardingEvent::OpenDemo, cx)),
                    ),
            )
            .child(div().flex_1().text_color(look.muted))
            .when(!ready, |d| {
                d.child(
                    Button::new("welcome-start-without")
                        .ghost()
                        .label("Start without an agent")
                        .disabled(importing)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.leave(OnboardingEvent::Finish, cx)),
                        ),
                )
            })
            .child(
                Button::new("welcome-start")
                    .primary()
                    .label(start)
                    .disabled(!ready || importing)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.selected_projects() > 0 {
                            this.import_selected(cx);
                        } else {
                            this.leave(OnboardingEvent::Finish, cx);
                        }
                    })),
            )
            .into_any_element()
    }

    fn access_section(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let expanded = self.show_access;
        let access = Button::new("onboarding-access")
            .w_full()
            .ghost()
            .h_auto()
            .px_3()
            .py_2()
            .aria_expanded(expanded)
            .icon(chevron(expanded))
            .label("Access and approvals (optional)")
            .on_click(cx.listener(|this, _, _, cx| {
                this.show_access = !this.show_access;
                cx.notify();
            }));
        v_flex()
            .rounded(look.radius)
            .border_1()
            .border_color(look.border)
            .bg(look.surface)
            .child(access)
            .when(expanded, |d| {
                d.child(
                    div()
                        .p_3()
                        .border_t_1()
                        .border_color(look.border)
                        .child(self.render_access(look, cx)),
                )
            })
            .into_any_element()
    }

    fn default_agent(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let selected = self.settings.default_provider_id.as_deref();
        let choices: Vec<_> = self
            .agents
            .iter()
            .filter(|a| !a.offline && a.available && !a.needs_account)
            .map(|agent| {
                let id = agent.id.clone();
                let active = selected == Some(id.as_str());
                Button::new(SharedString::from(format!("default-agent-{id}")))
                    .small()
                    .when(active, |b| b.primary().icon(IconName::Check))
                    .when(!active, |b| b.outline())
                    .label(agent.label.clone())
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_agent(id.clone(), cx)))
            })
            .collect();
        (!choices.is_empty()).then(|| {
            section(
                look,
                "Default agent for new chats",
                Some("You can pick a different agent in any chat."),
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .children(choices)
                    .into_any_element(),
            )
        })
    }

    fn render_approvals(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        section(
            look,
            "Default agent approval mode",
            Some("You can change this in Settings or in the chat composer."),
            card(
                look,
                RuntimeMode::ALL
                    .iter()
                    .map(|&mode| {
                        let selected = mode == self.settings.runtime_mode;
                        let description = if mode == RuntimeMode::FullAccess {
                            "Use with care. Agents can use tools without Perihelion asking first."
                        } else {
                            mode.description()
                        };
                        row(
                            look,
                            IconName::Shield,
                            mode.label(),
                            description,
                            Button::new(SharedString::from(format!(
                                "onboarding-runtime-{}",
                                mode.id()
                            )))
                            .outline()
                            .small()
                            .label(if selected { "Selected" } else { "Choose" })
                            .disabled(selected)
                            .accessibility_label(format!("{} mode", mode.label()))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.pick_runtime(mode, cx)),
                            ),
                        )
                    })
                    .collect(),
            ),
        )
    }
}

impl Render for OnboardingView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = Look::new(cx);
        let ready = self
            .welcome_agents(cx)
            .iter()
            .filter(|agent| agent.state.usable())
            .count();
        let headline = match ready {
            0 => "Set up your agents. Install, sign in, paste a code.".to_owned(),
            1 => "You're set. 1 agent ready.".to_owned(),
            n => format!("You're set. {n} agents ready."),
        };
        let body = v_flex()
            .w_full()
            .max_w(px(780.))
            .mx_auto()
            .px_6()
            .py_6()
            .gap_6()
            .child(art::mark(self.animate_mark && !cx.reduce_motion()))
            .child(div().text_2xl().font_semibold().child(headline))
            .child(labelled("Agents", self.render_agents(&look, cx)))
            .child(labelled(
                "Projects",
                self.render_projects(ready > 0, &look, cx),
            ))
            .children(self.default_agent(&look, cx))
            .child(self.access_section(&look, cx));
        v_flex()
            .id("onboarding")
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.header(&look, cx))
            .when_some(self.notice.clone(), |d, notice| {
                d.child(
                    div()
                        .px_6()
                        .py_2()
                        .text_sm()
                        .text_color(look.error)
                        .child(notice),
                )
            })
            .when_some(self.status.clone(), |d, status| {
                d.child(
                    div()
                        .px_6()
                        .py_2()
                        .text_sm()
                        .text_color(look.muted)
                        .child(status),
                )
            })
            .child(
                div()
                    .id("onboarding-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(
                div()
                    .w_full()
                    .border_t_1()
                    .border_color(look.border)
                    .child(self.footer(ready > 0, &look, cx)),
            )
    }
}
