//! "Source control providers" on "Source control & issues": a row per host with who is signed
//! in, a switch, "Rescan", and the tokens that can be saved for them.

use gpui_kit::component::{
    Disableable as _, Sizable as _, WindowExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState},
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Task, WeakEntity, Window, div, px,
};
use perihelion_engine::{Engine, SignInField};
use perihelion_git::{HostSignIn, PrHost, SOURCE_HOSTS, host_sign_in};

use super::{Look, SettingsView, setting_row};
use crate::motion::Button;

#[derive(Default)]
pub(super) struct HostsPanel {
    /// What the last scan said; empty while the first one runs.
    states: Vec<(PrHost, HostSignIn)>,
    /// Which of the sign-in fields hold something.
    saved: Vec<SignInField>,
    error: Option<SharedString>,
    _load: Option<Task<()>>,
}

fn title(host: PrHost) -> &'static str {
    match host {
        PrHost::Forgejo => "Forgejo / Gitea",
        _ => host.name(),
    }
}

/// One sign-in Settings can hold, saved and removed as a whole.
struct Group {
    id: &'static str,
    title: &'static str,
    note: &'static str,
    /// Field, label, placeholder and whether it is a secret.
    fields: &'static [(SignInField, &'static str, &'static str, bool)],
}

const SIGN_INS: [Group; 5] = [
    Group {
        id: "bitbucket-access",
        title: "Bitbucket access token",
        note: "For bitbucket.org. Used before the API token.",
        fields: &[(
            SignInField::AccessToken,
            "Access token",
            "Paste the token",
            true,
        )],
    },
    Group {
        id: "bitbucket-api",
        title: "Atlassian email and API token",
        note: "For bitbucket.org, instead of an access token.",
        fields: &[
            (
                SignInField::Email,
                "Atlassian account email",
                "you@example.com",
                false,
            ),
            (SignInField::ApiToken, "API token", "Paste the token", true),
        ],
    },
    Group {
        id: "bitbucket-server",
        title: "Bitbucket Data Center",
        note: "Your server's address and an HTTP access token.",
        fields: &[
            (
                SignInField::Server,
                "Server address",
                "https://bitbucket.example.com",
                false,
            ),
            (
                SignInField::ServerToken,
                "HTTP access token",
                "Paste the token",
                true,
            ),
        ],
    },
    Group {
        id: "gitcafe-token",
        title: "GitCafe token",
        note: "For git.cafe, instead of CAFE_TOKEN or the cafe program's sign-in.",
        fields: &[(SignInField::GitCafeToken, "Token", "Paste the token", true)],
    },
    Group {
        id: "tanstack-token",
        title: "TanStack Source token",
        note: "For source.tanstack.com, instead of SRC_TOKEN or the src program's sign-in.",
        fields: &[(SignInField::TanStackToken, "Token", "Paste the token", true)],
    },
];

/// The line under a host's name, and why publishing there needs a setup.
pub(crate) fn host_state(host: PrHost, sign_in: Option<&HostSignIn>) -> String {
    let (program, sign_in_with) = match host {
        PrHost::Bitbucket => ("curl", "Add a token below"),
        PrHost::GitCafe => ("curl", "Add a token below, or run cafe auth login"),
        PrHost::TanStackSource => ("curl", "Add a token below, or run src auth login --web"),
        PrHost::GitHub => ("gh", "gh auth login"),
        PrHost::GitLab => ("glab", "glab auth login"),
        PrHost::CursorOrigin => ("origin", "origin auth login"),
        PrHost::AzureDevOps => (
            "the Azure CLI (az), then run az extension add --name azure-devops",
            "az login",
        ),
        _ => (
            "fj or gt",
            "fj --host <server> auth add-token or gt auth login",
        ),
    };
    match sign_in {
        None => "Checking\u{2026}".to_owned(),
        Some(HostSignIn::Missing) => format!("Not available: install {program}."),
        Some(HostSignIn::SignedOut)
            if matches!(
                host,
                PrHost::Bitbucket | PrHost::GitCafe | PrHost::TanStackSource
            ) =>
        {
            format!("Not signed in. {sign_in_with}.")
        }
        Some(HostSignIn::SignedOut) => format!("Not signed in. Run {sign_in_with}."),
        Some(HostSignIn::SignedIn(accounts)) => format!("Signed in: {}.", accounts.join(", ")),
        Some(HostSignIn::Unknown(why)) => format!("Could not check: {why}"),
    }
}

impl SettingsView {
    /// Shows `states` as if the programs had said them.
    #[cfg(test)]
    pub(crate) fn show_source_hosts(
        &mut self,
        states: Vec<(PrHost, HostSignIn)>,
        cx: &mut Context<Self>,
    ) {
        self.hosts.states = states;
        cx.notify();
    }

    /// Opens on the page these rows are on.
    pub(crate) fn show_source_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select_tab(super::SettingsTab::SourceControl, window, cx);
    }

    /// Forgets the sign-ins found so far and asks each host's program again.
    pub(super) fn refresh_source_hosts(&mut self, cx: &mut Context<Self>) {
        match self.engine.sign_in_saved() {
            Ok(saved) => self.hosts.saved = saved,
            Err(error) => self.hosts.error = Some(error.to_string().into()),
        }
        // Tests set the states themselves: they must not reach the user's programs.
        if cfg!(test) {
            return;
        }
        self.engine.apply_source_hosts();
        self.hosts.states.clear();
        let off = self.settings.source_hosts_off.clone();
        self.hosts._load = Some(cx.spawn(async move |this, cx| {
            let states = cx
                .background_spawn(async move {
                    SOURCE_HOSTS
                        .into_iter()
                        .filter(|host| !off.contains(host))
                        .map(|host| (host, host_sign_in(host)))
                        .collect()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.hosts.states = states;
                cx.notify();
            });
        }));
    }

    fn switch_source_host(&mut self, host: PrHost, on: bool, cx: &mut Context<Self>) {
        self.set(cx, |settings| {
            settings.source_hosts_off.retain(|off| *off != host);
            if !on {
                settings.source_hosts_off.push(host);
            }
        });
        self.refresh_source_hosts(cx);
        cx.notify();
    }

    pub(super) fn source_hosts_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let rescan = Button::new("source-hosts-rescan")
            .outline()
            .small()
            .label("Rescan")
            .accessibility_label("Rescan source control providers")
            .on_click(cx.listener(|this, _, _, cx| {
                this.refresh_source_hosts(cx);
                cx.notify();
            }));
        let mut rows = vec![setting_row(
            look,
            "Sign-ins",
            Some("A host switched off is neither read nor written.".into()),
            rescan,
        )];
        let locked = self.locked_by(&["source_hosts_off"]);
        for host in SOURCE_HOSTS {
            let on = !self.settings.source_hosts_off.contains(&host);
            let note = if on {
                let found = self.hosts.states.iter().find(|(of, _)| *of == host);
                host_state(host, found.map(|(_, sign_in)| sign_in))
            } else {
                "Switched off.".to_owned()
            };
            let switch = Switch::new(SharedString::from(format!("source-host-{}", host.name())))
                .accessibility_label(format!("Use {}", title(host)))
                .checked(on)
                .disabled(locked.is_some())
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    this.switch_source_host(host, *on, cx)
                }));
            rows.push(setting_row(
                look,
                title(host),
                Some(note.into()),
                super::managed_note(locked.clone(), switch),
            ));
        }
        for group in &SIGN_INS {
            rows.push(self.sign_in_row(look, group, cx));
        }
        if let Some(error) = &self.hosts.error {
            rows.push(
                div()
                    .px_4()
                    .py_2()
                    .text_xs()
                    .text_color(look.muted)
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        rows
    }

    fn sign_in_row(
        &self,
        look: &Look,
        group: &'static Group,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let saved = group
            .fields
            .iter()
            .any(|(field, ..)| self.hosts.saved.contains(field));
        let set = Button::new(SharedString::from(format!("{}-set", group.id)))
            .outline()
            .small()
            .label(if saved { "Replace" } else { "Add" })
            .accessibility_label(format!("Set {}", group.title))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_sign_in(group, window, cx);
            }));
        let remove = saved.then(|| {
            Button::new(SharedString::from(format!("{}-remove", group.id)))
                .ghost()
                .small()
                .label("Remove")
                .accessibility_label(format!("Remove {}", group.title))
                .on_click(cx.listener(move |this, _, _, cx| this.remove_sign_in(group, cx)))
        });
        let note = match saved {
            true => format!("Saved. {}", group.note),
            false => group.note.to_owned(),
        };
        setting_row(
            look,
            group.title,
            Some(note.into()),
            h_flex()
                .gap_2()
                .child(set)
                .children(remove)
                .into_any_element(),
        )
    }

    fn remove_sign_in(&mut self, group: &'static Group, cx: &mut Context<Self>) {
        let empty: Vec<_> = group
            .fields
            .iter()
            .map(|(field, ..)| (*field, String::new()))
            .collect();
        self.hosts.error = self
            .engine
            .set_sign_in(&empty)
            .err()
            .map(|error| error.to_string().into());
        self.reload_sign_ins(cx);
    }

    /// Reads what was just saved and asks who it belongs to.
    fn reload_sign_ins(&mut self, cx: &mut Context<Self>) {
        // The settings this view holds are older than what the engine just wrote.
        if let Ok(settings) = self.engine.settings() {
            self.settings.bitbucket = settings.bitbucket.clone();
            self.saved_settings.bitbucket = settings.bitbucket;
        }
        self.refresh_source_hosts(cx);
        cx.notify();
    }

    fn open_sign_in(&mut self, group: &'static Group, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let engine = self.engine.clone();
        let form = cx.new(|cx| SignInForm::new(owner, engine, group, window, cx));
        crate::dialogs::form(window, cx, move |dialog, _, cx| {
            dialog
                .title(group.title)
                .description("Tokens are kept in the keychain.")
                .width(px(448.))
                .child(form.clone())
                .footer(form.update(cx, |form, cx| form.buttons(cx)))
        });
    }
}

/// The dialog that takes one sign-in.
struct SignInForm {
    owner: WeakEntity<SettingsView>,
    engine: Engine,
    group: &'static Group,
    inputs: Vec<Entity<InputState>>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl SignInForm {
    fn new(
        owner: WeakEntity<SettingsView>,
        engine: Engine,
        group: &'static Group,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let inputs: Vec<Entity<InputState>> = group
            .fields
            .iter()
            .map(|&(field, _, placeholder, secret)| {
                // What is not a secret is shown as saved, to be edited.
                let held = engine.sign_in_value(field).unwrap_or_default();
                cx.new(|cx| {
                    let mut state = InputState::new(window, cx)
                        .placeholder(placeholder)
                        .masked(secret);
                    state.set_value(held, window, cx);
                    state
                })
            })
            .collect();
        let subscriptions =
            inputs
                .iter()
                .map(|input| {
                    cx.subscribe_in(input, window, |this: &mut Self, _, event, window, cx| {
                        match event {
                            InputEvent::PressEnter { .. } => this.save(window, cx),
                            InputEvent::Change => {
                                this.error = None;
                                cx.notify();
                            }
                            _ => {}
                        }
                    })
                })
                .collect();
        Self {
            owner,
            engine,
            group,
            inputs,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let values: Vec<(SignInField, String)> = self
            .group
            .fields
            .iter()
            .zip(&self.inputs)
            .map(|(&(field, ..), input)| (field, input.read(cx).value().trim().to_owned()))
            .collect();
        if values.iter().any(|(_, value)| value.is_empty()) {
            self.error = Some("Fill in every field.".into());
            cx.notify();
            return;
        }
        match self.engine.set_sign_in(&values) {
            Ok(()) => {
                window.close_dialog(cx);
                let _ = self.owner.update(cx, |owner, cx| owner.reload_sign_ins(cx));
            }
            Err(error) => {
                self.error = Some(error.to_string().into());
                cx.notify();
            }
        }
    }

    fn buttons(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let form = cx.entity();
        let empty = self.inputs.is_empty();
        v_flex()
            .w_full()
            .gap_2()
            .children(crate::dialogs::form_error(self.error.clone(), cx))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("sign-in-cancel")
                            .outline()
                            .label("Cancel")
                            .accessibility_label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("sign-in-save")
                            .primary()
                            .label("Save")
                            .accessibility_label("Save the sign-in")
                            .disabled(empty)
                            .on_click(move |_, window, cx| {
                                form.update(cx, |form, cx| form.save(window, cx))
                            }),
                    ),
            )
            .into_any_element()
    }
}

impl Render for SignInForm {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_3()
            .children(
                self.group
                    .fields
                    .iter()
                    .zip(&self.inputs)
                    .map(|(&(_, label, ..), input)| {
                        v_flex()
                            .gap_1()
                            .child(div().text_xs().child(label))
                            .child(Input::new(input).aria_label(label))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_state_says_what_to_do() {
        let signed_in = HostSignIn::SignedIn(vec!["ana on codeberg.org".into()]);
        assert_eq!(
            host_state(PrHost::Forgejo, Some(&signed_in)),
            "Signed in: ana on codeberg.org."
        );
        assert_eq!(
            host_state(PrHost::GitLab, Some(&HostSignIn::SignedOut)),
            "Not signed in. Run glab auth login."
        );
        assert_eq!(
            host_state(PrHost::GitHub, Some(&HostSignIn::Missing)),
            "Not available: install gh."
        );
        assert_eq!(
            host_state(PrHost::GitCafe, Some(&HostSignIn::SignedOut)),
            "Not signed in. Add a token below, or run cafe auth login."
        );
        assert_eq!(
            host_state(PrHost::TanStackSource, Some(&HostSignIn::SignedOut)),
            "Not signed in. Add a token below, or run src auth login --web."
        );
        assert_eq!(
            host_state(PrHost::CursorOrigin, Some(&HostSignIn::SignedOut)),
            "Not signed in. Run origin auth login."
        );
    }
}
