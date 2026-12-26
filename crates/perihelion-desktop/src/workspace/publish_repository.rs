//! "Publish repository": puts a project's repository on a source host, with T3 Code's choice
//! of host, path and visibility. Nothing is created until the user presses "Publish" here.

use std::path::PathBuf;

use gpui_kit::component::WindowExt as _;
use gpui_kit::{ElementId, Task};
use perihelion_git::{
    HostSignIn, PrHost, Publication, PublishHost, PublishProtocol, Published, host_sign_in,
};

use super::*;

/// What the dialog is doing.
enum Stage {
    Editing,
    Publishing,
    Done(Published),
}

struct PublishForm {
    owner: WeakEntity<Workspace>,
    dir: PathBuf,
    /// The project folder's name, the repository's suggested one.
    folder: String,
    name: Entity<InputState>,
    remote: Entity<InputState>,
    to: PublishHost,
    private: bool,
    protocol: PublishProtocol,
    advanced: bool,
    /// The user picked the host or typed a name, which a finished scan must not replace.
    chosen: bool,
    typed: bool,
    off: Vec<PrHost>,
    /// Empty while the hosts' programs are asked.
    found: Vec<(PrHost, HostSignIn)>,
    stage: Stage,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
    _scan: Option<Task<()>>,
}

/// The accounts of `to` among what its host said: Bitbucket has two editions.
fn accounts_of(to: PublishHost, accounts: &[String]) -> Vec<&str> {
    let cloud =
        |account: &str| account == "bitbucket.org" || account.ends_with(" on bitbucket.org");
    accounts
        .iter()
        .map(String::as_str)
        .filter(|account| match to {
            PublishHost::Bitbucket => cloud(account),
            PublishHost::BitbucketDataCenter => !cloud(account),
            _ => true,
        })
        .collect()
}

/// `None` when a repository can be published there, else why not.
fn setup_needed(to: PublishHost, found: Option<&HostSignIn>) -> Option<String> {
    let host = to.host();
    let said = |sign_in| Some(crate::settings_view::host_state(host, Some(sign_in)));
    match found {
        // Not asked yet: publishing says what is wrong.
        None | Some(HostSignIn::Unknown(_)) => None,
        Some(HostSignIn::SignedIn(accounts)) if accounts_of(to, accounts).is_empty() => {
            said(&HostSignIn::SignedOut)
        }
        Some(HostSignIn::SignedIn(_)) => None,
        Some(sign_in) => said(sign_in),
    }
}

/// The server the path is below, and the account that owns new repositories there.
fn destination(to: PublishHost, found: Option<&HostSignIn>) -> (String, String) {
    let first = match found {
        Some(HostSignIn::SignedIn(accounts)) => accounts_of(to, accounts).first().copied(),
        _ => None,
    };
    let (account, server) = match first.map(|first| first.split_once(" on ").ok_or(first)) {
        Some(Ok((account, server))) => (account, server),
        Some(Err(server)) => ("", server),
        None => ("", ""),
    };
    let server = server.split_once("://").map_or(server, |(_, rest)| rest);
    let server = match to {
        PublishHost::Bitbucket => "bitbucket.org".to_owned(),
        PublishHost::AzureDevOps => "dev.azure.com".to_owned(),
        PublishHost::GitCafe => "git.cafe".to_owned(),
        PublishHost::TanStackSource => "source.tanstack.com".to_owned(),
        PublishHost::CursorOrigin => "origin.cursor.com".to_owned(),
        PublishHost::GitHub => std::env::var("GH_HOST").unwrap_or_else(|_| "github.com".to_owned()),
        _ => server.trim_end_matches('/').to_owned(),
    };
    // A Bitbucket or Azure account is not a workspace or a project.
    let account = match to {
        PublishHost::GitHub
        | PublishHost::GitLab
        | PublishHost::Forgejo
        | PublishHost::GitCafe
        | PublishHost::TanStackSource
        | PublishHost::CursorOrigin => account.to_owned(),
        _ => String::new(),
    };
    (server, account)
}

impl PublishForm {
    fn found(&self, to: PublishHost) -> Option<&HostSignIn> {
        let found = self.found.iter().find(|(host, _)| *host == to.host());
        found.map(|(_, sign_in)| sign_in)
    }

    /// The hosts to choose from, those that are ready first. One switched off is not offered.
    fn offered(&self) -> Vec<PublishHost> {
        let mut offered: Vec<PublishHost> = PublishHost::ALL
            .into_iter()
            .filter(|to| !self.off.contains(&to.host()))
            .collect();
        offered.sort_by_key(|to| setup_needed(*to, self.found(*to)).is_some());
        offered
    }

    /// The path as suggested for the chosen host, until the user types one.
    fn suggest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.name.update(cx, |input, cx| {
            input.set_placeholder(self.to.path_hint(), window, cx);
        });
        if self.typed {
            return;
        }
        let account = destination(self.to, self.found(self.to)).1;
        let value = match account.as_str() {
            "" => self.folder.clone(),
            account => format!("{account}/{}", self.folder),
        };
        self.name
            .update(cx, |input, cx| input.set_value(value, window, cx));
    }

    fn scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Tests must not reach the user's programs.
        if cfg!(test) {
            return;
        }
        let mut hosts: Vec<PrHost> = self.offered().into_iter().map(PublishHost::host).collect();
        hosts.sort_by_key(|host| host.name());
        hosts.dedup();
        self._scan = Some(cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    hosts
                        .into_iter()
                        .map(|host| (host, host_sign_in(host)))
                        .collect()
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.found = found;
                let ready = |to: &PublishHost| setup_needed(*to, this.found(*to)).is_none();
                if !this.chosen
                    && !ready(&this.to)
                    && let Some(first) = this.offered().into_iter().find(ready)
                {
                    this.to = first;
                }
                this.suggest(window, cx);
                cx.notify();
            });
        }));
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Editing) {
            return;
        }
        let name = self.name.read(cx).value().trim().to_string();
        let remote = self.remote.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some("Enter a repository name.".into());
            cx.notify();
            return;
        }
        if let Some(why) = setup_needed(self.to, self.found(self.to)) {
            self.error = Some(why.into());
            cx.notify();
            return;
        }
        self.stage = Stage::Publishing;
        self.error = None;
        cx.notify();
        let request = Request {
            dir: self.dir.clone(),
            to: self.to,
            name,
            // Where the choice is not shown, what was picked for another host is not sent.
            private: self.private || !self.to.has_visibility(),
            protocol: self.protocol,
            remote: if remote.is_empty() {
                "origin".to_owned()
            } else {
                remote
            },
        };
        let form = cx.entity().downgrade();
        let _ = self.owner.update(cx, |owner, cx| {
            owner.publish_repository(request, form, window, cx)
        });
    }

    fn finished(&mut self, published: perihelion_git::Result<Published>, cx: &mut Context<Self>) {
        match published {
            Ok(published) => self.stage = Stage::Done(published),
            Err(error) => {
                self.stage = Stage::Editing;
                self.error = Some(error.to_string().into());
            }
        }
        cx.notify();
    }

    fn choice(&self, id: impl Into<ElementId>, label: &'static str, selected: bool) -> Button {
        Button::new(id)
            .outline()
            .label(label)
            .accessibility_label(label)
            .selected(selected)
            // Public or private must be unmistakable.
            .when(selected, |button| button.icon(IconName::Check))
            .disabled(matches!(self.stage, Stage::Publishing))
    }

    fn hosts(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let muted = cx.theme().muted_foreground;
        let cards = self.offered().into_iter().map(|to| {
            let id = SharedString::from(format!("publish-host-{}", to.label()));
            match setup_needed(to, self.found(to)) {
                None => self
                    .choice(id, to.label(), self.to == to)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.to = to;
                        this.chosen = true;
                        this.error = None;
                        this.suggest(window, cx);
                        cx.notify();
                    }))
                    .into_any_element(),
                Some(why) => h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().text_sm().text_color(muted).child(to.label()))
                    .child(
                        Button::new(id)
                            .outline()
                            .xsmall()
                            .label("Setup required")
                            .accessibility_label(format!("Set up {}: {why}", to.label()))
                            .tooltip(why)
                            .on_click(cx.listener(|this, _, window, cx| {
                                window.close_dialog(cx);
                                let _ = this.owner.update(cx, |owner, cx| {
                                    owner.open_source_control_settings(window, cx)
                                });
                            })),
                    )
                    .into_any_element(),
            }
        });
        h_flex().flex_wrap().gap_2().children(cards)
    }

    fn buttons(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let row = h_flex().w_full().flex_wrap().justify_end().gap_2();
        if matches!(self.stage, Stage::Done(_)) {
            return row.child(
                Button::new("publish-done")
                    .primary()
                    .label("Done")
                    .accessibility_label("Done")
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            );
        }
        let busy = matches!(self.stage, Stage::Publishing);
        row.children(crate::dialogs::form_error(self.error.clone(), cx))
            .child(
                Button::new("publish-cancel")
                    .outline()
                    .label(if busy { "Close" } else { "Cancel" })
                    .accessibility_label(if busy { "Close" } else { "Cancel" })
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("publish-start")
                    .primary()
                    .label(if busy {
                        "Publishing\u{2026}"
                    } else {
                        "Publish"
                    })
                    .accessibility_label("Publish")
                    .disabled(busy || setup_needed(self.to, self.found(self.to)).is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            )
    }

    fn done(&self, published: &Published, cx: &mut Context<Self>) -> gpui_kit::Div {
        let muted = cx.theme().muted_foreground;
        let (title, said) = match &published.branch {
            Some(branch) => (
                "Repository published",
                format!("{branch} is now live on {}.", self.to.label()),
            ),
            None => (
                "Repository created",
                format!(
                    "Remote \"{}\" is set up. Make a commit and push it to share your code.",
                    self.remote.read(cx).value()
                ),
            ),
        };
        let url = published.web_url.clone();
        v_flex()
            .gap_2()
            .child(div().text_sm().font_medium().child(title))
            .child(div().text_xs().text_color(muted).child(said))
            .child(div().text_xs().child(self.name.read(cx).value()))
            .when(!url.is_empty(), |column| {
                let label = format!("Open on {}", self.to.label());
                column.child(
                    Button::new("publish-open")
                        .outline()
                        .label(label.clone())
                        .accessibility_label(label)
                        .on_click(move |_, _, cx| {
                            if let Err(why) = crate::links::open_url(&url, cx) {
                                log::warn!("{why}");
                            }
                        }),
                )
            })
    }
}

impl Render for PublishForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Stage::Done(published) = &self.stage {
            let published = published.clone();
            return self.done(&published, cx);
        }
        let muted = cx.theme().muted_foreground;
        let title = |text: &'static str| div().text_sm().font_medium().child(text);
        let note = |text: SharedString| div().text_xs().text_color(muted).child(text);
        let server = destination(self.to, self.found(self.to)).0;
        let advanced = self.advanced.then(|| {
            v_flex()
                .gap_2()
                .child(title("Remote"))
                .child(
                    Input::new(&self.remote)
                        .id("publish-remote")
                        .aria_label("Remote"),
                )
                .when(self.to.has_ssh(), |fields| {
                    fields.child(title("Protocol")).child(
                        h_flex()
                            .gap_2()
                            .child(
                                self.choice(
                                    "publish-ssh",
                                    "SSH",
                                    self.protocol == PublishProtocol::Ssh,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.protocol = PublishProtocol::Ssh;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                self.choice(
                                    "publish-https",
                                    "HTTPS",
                                    self.protocol == PublishProtocol::Https,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.protocol = PublishProtocol::Https;
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                })
        });
        let visibility = if !self.to.has_visibility() {
            let who = match self.to {
                PublishHost::CursorOrigin => "Cursor Origin repositories are private.",
                _ => "The project's permissions decide who can see it.",
            };
            note(who.into()).into_any_element()
        } else {
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            self.choice("publish-private", "Private", self.private)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.private = true;
                                    cx.notify();
                                })),
                        )
                        .child(
                            self.choice("publish-public", "Public", !self.private)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.private = false;
                                    cx.notify();
                                })),
                        ),
                )
                .child(note(if self.private {
                    "Only invited people".into()
                } else {
                    "Anyone on the web".into()
                }))
                .into_any_element()
        };
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(title("Provider"))
                    .child(self.hosts(cx)),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(title("Repository"))
                    .child(
                        Input::new(&self.name)
                            .id("publish-name")
                            .aria_label("Repository"),
                    )
                    .child(note(match server.as_str() {
                        "" => format!("{}, on {}.", self.to.path_hint(), self.to.label()).into(),
                        server => format!("{server}/{}", self.to.path_hint()).into(),
                    })),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(title("Visibility"))
                    .child(visibility),
            )
            .child(
                Button::new("publish-advanced")
                    .ghost()
                    .small()
                    .label("Advanced")
                    .accessibility_label("Advanced")
                    .icon(if self.advanced {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.advanced = !this.advanced;
                        cx.notify();
                    })),
            )
            .children(advanced)
            .when(matches!(self.stage, Stage::Publishing), |column| {
                let label = format!("Publishing repository to {}\u{2026}", self.to.label());
                column.child(note(label.into()))
            })
    }
}

/// What the user asked to publish.
struct Request {
    dir: PathBuf,
    to: PublishHost,
    name: String,
    private: bool,
    protocol: PublishProtocol,
    remote: String,
}

impl Workspace {
    pub(super) fn open_publish(
        &mut self,
        root_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = PathBuf::from(root_path);
        let folder = dir
            .file_name()
            .map(|name| name.to_string_lossy().replace(' ', "-"))
            .unwrap_or_default();
        // GitHub names don't start with a dot or a dash.
        let folder = folder.trim_start_matches(['.', '-']).to_string();
        let off = self
            .engine
            .settings()
            .map(|settings| settings.source_hosts_off)
            .unwrap_or_default();
        let owner = cx.entity().downgrade();
        let name = cx.new(|cx| InputState::new(window, cx));
        let remote = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("origin");
            state.set_value("origin", window, cx);
            state
        });
        let form = cx.new(|cx| {
            let subscriptions = [&name, &remote]
                .map(|input| {
                    cx.subscribe_in(
                        input,
                        window,
                        |this: &mut PublishForm, input, event: &InputEvent, window, cx| match event
                        {
                            InputEvent::PressEnter { .. } => this.submit(window, cx),
                            InputEvent::Change => {
                                this.typed |= *input == this.name;
                                this.error = None;
                                cx.notify();
                            }
                            _ => {}
                        },
                    )
                })
                .into();
            let mut form = PublishForm {
                owner,
                dir,
                folder,
                name,
                remote,
                to: PublishHost::GitHub,
                private: true,
                protocol: PublishProtocol::Ssh,
                advanced: false,
                chosen: false,
                typed: false,
                off,
                found: Vec::new(),
                stage: Stage::Editing,
                error: None,
                _subscriptions: subscriptions,
                _scan: None,
            };
            if let Some(first) = form.offered().first() {
                form.to = *first;
            }
            form.suggest(window, cx);
            // Filling the field in is not the user's typing.
            form.typed = false;
            form.scan(window, cx);
            form
        });
        crate::dialogs::form(window, cx, move |dialog, _, cx| {
            dialog
                .title("Publish repository")
                .width(px(448.))
                .child(form.clone())
                .footer(form.update(cx, |view, cx| view.buttons(cx)))
        });
    }

    /// Publishes the project of the chat on screen.
    pub(super) fn publish_open_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(root) = self
            .open
            .as_ref()
            .map(|open| open.project.root_path.clone())
        {
            self.open_publish(&root, window, cx);
        }
    }

    fn open_source_control_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_settings(false, window, cx);
        if let Some((view, _)) = &self.settings_view {
            view.clone()
                .update(cx, |view, cx| view.show_source_control(window, cx));
        }
    }

    fn publish_repository(
        &mut self,
        request: Request,
        form: WeakEntity<PublishForm>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.progress(format!("Publishing {}\u{2026}", request.name));
        cx.notify();
        let task = cx.background_spawn(async move {
            let publication = Publication {
                to: request.to,
                repository: &request.name,
                private: request.private,
                protocol: Some(request.protocol),
                remote: &request.remote,
            };
            perihelion_git::publish(&request.dir, &publication, "gh")
        });
        cx.spawn_in(window, async move |this, cx| {
            let published = task.await;
            let _ = this.update(cx, |this, cx| {
                match &published {
                    Ok(published) if published.branch.is_some() => {
                        this.succeed("Repository published.")
                    }
                    Ok(_) => this.succeed("Repository created."),
                    Err(error) => this.fail_and_keep("Publish failed", error),
                }
                let _ = form.update(cx, |form, cx| form.finished(published, cx));
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::{HostSignIn, PublishHost, accounts_of, destination, setup_needed};
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[test]
    fn a_host_is_ready_only_with_an_account_of_its_own() {
        let one = |account: &str| HostSignIn::SignedIn(vec![account.to_owned()]);
        let cloud = one("Ana on bitbucket.org");
        assert_eq!(setup_needed(PublishHost::Bitbucket, Some(&cloud)), None);
        assert!(setup_needed(PublishHost::BitbucketDataCenter, Some(&cloud)).is_some());
        assert!(
            accounts_of(PublishHost::Bitbucket, &["bo on https://dc.example".into()]).is_empty()
        );
        assert!(setup_needed(PublishHost::GitHub, Some(&HostSignIn::Missing)).is_some());
        assert_eq!(
            setup_needed(PublishHost::GitLab, Some(&HostSignIn::SignedOut)).as_deref(),
            Some("Not signed in. Run glab auth login.")
        );
        let unknown = HostSignIn::Unknown("offline".into());
        assert_eq!(setup_needed(PublishHost::Forgejo, Some(&unknown)), None);
        assert_eq!(
            destination(PublishHost::GitLab, Some(&one("ana on gitlab.example"))),
            ("gitlab.example".to_owned(), "ana".to_owned())
        );
        assert_eq!(
            destination(PublishHost::Forgejo, Some(&one("codeberg.org"))),
            ("codeberg.org".to_owned(), String::new())
        );
        assert_eq!(
            destination(PublishHost::Bitbucket, Some(&cloud)),
            ("bitbucket.org".to_owned(), String::new())
        );
    }

    // An origin stops before `gh` runs, so nothing leaves the machine.
    #[gpui_kit::test]
    fn an_existing_origin_is_kept(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        let repo = tempfile::tempdir().unwrap();
        perihelion_git::init_repository(repo.path()).unwrap();
        let status = std::process::Command::new("git")
            .args(["remote", "add", "origin", "https://example.invalid/a.git"])
            .current_dir(repo.path())
            .status()
            .unwrap();
        assert!(status.success());
        let root = repo.path().to_string_lossy().into_owned();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| owner.open_publish(&root, window, cx));
            window.render_frame(app);
            window.click("publish-start", app);
        })
        .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| {
            let notice = owner.notice.clone().unwrap_or_default();
            assert!(notice.contains("already has an origin remote"), "{notice}");
        });
    }
}
