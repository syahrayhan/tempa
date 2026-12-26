//! "Source control providers" on "Source control & issues": a row per host with who is signed
//! in, a switch, and "Rescan".

use gpui_kit::component::{Sizable as _, switch::Switch};
use gpui_kit::{AnyElement, AppContext as _, Context, IntoElement as _, SharedString, Task};
use perihelion_git::{HostSignIn, PrHost, SOURCE_HOSTS, host_sign_in};

use super::{Look, SettingsView, setting_row};
use crate::motion::Button;

#[derive(Default)]
pub(super) struct HostsPanel {
    /// What the last scan said; empty while the first one runs.
    states: Vec<(PrHost, HostSignIn)>,
    _load: Option<Task<()>>,
}

fn title(host: PrHost) -> &'static str {
    match host {
        PrHost::Forgejo => "Forgejo / Gitea",
        _ => host.name(),
    }
}

/// The line under a host's name.
fn state(host: PrHost, sign_in: Option<&HostSignIn>) -> String {
    let (program, sign_in_with) = match host {
        PrHost::GitHub => ("gh", "gh auth login"),
        PrHost::GitLab => ("glab", "glab auth login"),
        _ => (
            "fj or gt",
            "fj --host <server> auth add-token or gt auth login",
        ),
    };
    match sign_in {
        None => "Checking\u{2026}".to_owned(),
        Some(HostSignIn::Missing) => format!("Not available: install {program}."),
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

    /// Forgets the sign-ins found so far and asks each host's program again.
    pub(super) fn refresh_source_hosts(&mut self, cx: &mut Context<Self>) {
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
        for host in SOURCE_HOSTS {
            let on = !self.settings.source_hosts_off.contains(&host);
            let note = if on {
                let found = self.hosts.states.iter().find(|(of, _)| *of == host);
                state(host, found.map(|(_, sign_in)| sign_in))
            } else {
                "Switched off.".to_owned()
            };
            let switch = Switch::new(SharedString::from(format!("source-host-{}", host.name())))
                .accessibility_label(format!("Use {}", title(host)))
                .checked(on)
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    this.switch_source_host(host, *on, cx)
                }));
            rows.push(setting_row(
                look,
                title(host),
                Some(note.into()),
                switch.into_any_element(),
            ));
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_state_says_what_to_do() {
        let signed_in = HostSignIn::SignedIn(vec!["ana on codeberg.org".into()]);
        assert_eq!(
            state(PrHost::Forgejo, Some(&signed_in)),
            "Signed in: ana on codeberg.org."
        );
        assert_eq!(
            state(PrHost::GitLab, Some(&HostSignIn::SignedOut)),
            "Not signed in. Run glab auth login."
        );
        assert_eq!(
            state(PrHost::GitHub, Some(&HostSignIn::Missing)),
            "Not available: install gh."
        );
    }
}
