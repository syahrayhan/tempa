//! "GitHub" on "Source control & issues": the saved tokens, and which account each host is
//! read and written as.

use gpui_kit::component::{
    Disableable as _, Sizable as _, WindowExt as _,
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Task, WeakEntity, Window, div, px,
};
use perihelion_engine::{Engine, GithubStatus};

use super::{Look, SettingsView, setting_row};
use crate::motion::Button;

#[derive(Default)]
pub(super) struct GithubPanel {
    /// What the last read said; `None` while it runs for the first time.
    pub(super) status: Option<GithubStatus>,
    pub(super) token_hosts: Vec<String>,
    pub(super) error: Option<SharedString>,
    _load: Option<Task<()>>,
}

impl SettingsView {
    /// Reads the saved hosts, then asks `gh` who is signed in.
    pub(super) fn refresh_github(&mut self, cx: &mut Context<Self>) {
        match self.engine.github_token_hosts() {
            Ok(hosts) => self.github.token_hosts = hosts,
            Err(error) => self.github.error = Some(error.to_string().into()),
        }
        // Tests set the status themselves: they must not reach the user's `gh`.
        if cfg!(test) {
            return;
        }
        let engine = self.engine.clone();
        self.github.status = None;
        self.github._load = Some(cx.spawn(async move |this, cx| {
            let status = cx
                .background_spawn(async move { engine.github_status() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.github.status = Some(status);
                cx.notify();
            });
        }));
    }

    fn remove_github_token(&mut self, host: String, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        self.github.error = None;
        cx.spawn(async move |this, cx| {
            let removed = cx
                .background_spawn(async move { engine.set_github_token(&host, "") })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = removed {
                    this.github.error = Some(error.to_string().into());
                }
                this.refresh_github(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn open_github_token(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let engine = self.engine.clone();
        let form = cx.new(|cx| TokenForm::new(owner, engine, &host, window, cx));
        crate::dialogs::form(window, cx, move |dialog, _, cx| {
            dialog
                .title("GitHub token")
                .description(
                    "Saved in the keychain. It is used before GH_TOKEN and the gh login. Give it \
                     read and write access to pull requests and contents.",
                )
                .width(px(448.))
                .child(form.clone())
                .footer(form.update(cx, |form, cx| form.buttons(cx)))
        });
    }

    pub(super) fn github_section(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let add = Button::new("github-add-token")
            .outline()
            .small()
            .label("Add token")
            .accessibility_label("Add a GitHub token")
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_github_token("github.com".to_owned(), window, cx)
            }));
        let mut rows = vec![setting_row(
            look,
            "GitHub token",
            Some(
                "For github.com or a GitHub Enterprise server, kept in the keychain. A saved \
                 token is used before GH_TOKEN and the gh login."
                    .into(),
            ),
            add,
        )];
        for host in &self.github.token_hosts {
            rows.push(self.github_token_row(look, host, cx));
        }
        let rescan = Button::new("github-rescan")
            .outline()
            .small()
            .label("Rescan")
            .accessibility_label("Rescan GitHub accounts")
            .on_click(cx.listener(|this, _, _, cx| {
                this.refresh_github(cx);
                cx.notify();
            }));
        rows.push(setting_row(
            look,
            "GitHub account",
            Some("The account each host is read and written as, and why.".into()),
            rescan,
        ));
        match &self.github.status {
            None => rows.push(line(look, "Checking\u{2026}".into())),
            Some(status) => {
                for host in &status.hosts {
                    let account = host.account.as_deref().unwrap_or("Not signed in");
                    rows.push(
                        v_flex()
                            .px_4()
                            .py_2()
                            .child(
                                div()
                                    .text_sm()
                                    .child(format!("{} \u{b7} {account}", host.host)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(look.muted)
                                    .child(host.used.clone()),
                            )
                            .into_any_element(),
                    );
                }
                if let Some(problem) = &status.problem {
                    rows.push(line(look, problem.clone().into()));
                }
            }
        }
        if let Some(error) = &self.github.error {
            rows.push(line(look, error.clone()));
        }
        rows
    }

    fn github_token_row(&self, look: &Look, host: &str, cx: &mut Context<Self>) -> AnyElement {
        let replace = {
            let host = host.to_owned();
            Button::new(SharedString::from(format!("github-replace-{host}")))
                .ghost()
                .small()
                .label("Replace")
                .accessibility_label(format!("Replace the token for {host}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_github_token(host.clone(), window, cx)
                }))
        };
        let remove = {
            let host = host.to_owned();
            Button::new(SharedString::from(format!("github-remove-{host}")))
                .ghost()
                .small()
                .label("Remove")
                .accessibility_label(format!("Remove the token for {host}"))
                .on_click(
                    cx.listener(move |this, _, _, cx| this.remove_github_token(host.clone(), cx)),
                )
        };
        h_flex()
            .px_4()
            .py_2()
            .gap_2()
            .flex_wrap()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(200.))
                    .child(div().text_sm().child(host.to_owned()))
                    .child(div().text_xs().text_color(look.muted).child("Saved")),
            )
            .child(replace)
            .child(remove)
            .into_any_element()
    }
}

fn line(look: &Look, text: SharedString) -> AnyElement {
    div()
        .px_4()
        .py_2()
        .text_xs()
        .text_color(look.muted)
        .child(text)
        .into_any_element()
}

/// The dialog that takes a token and checks it with GitHub before it is saved.
struct TokenForm {
    owner: WeakEntity<SettingsView>,
    engine: Engine,
    host: Entity<InputState>,
    token: Entity<InputState>,
    busy: bool,
    error: Option<SharedString>,
    _subscriptions: [Subscription; 2],
}

impl TokenForm {
    fn new(
        owner: WeakEntity<SettingsView>,
        engine: Engine,
        host: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let value = host.to_owned();
        let host = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("github.com");
            state.set_value(value, window, cx);
            state
        });
        let token = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste the token")
                .masked(true)
        });
        let watch = |input: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>| {
            cx.subscribe_in(
                input,
                window,
                |this: &mut Self, _, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.save(window, cx),
                    InputEvent::Change => {
                        this.error = None;
                        cx.notify();
                    }
                    _ => {}
                },
            )
        };
        let subscriptions = [watch(&host, window, cx), watch(&token, window, cx)];
        Self {
            owner,
            engine,
            host,
            token,
            busy: false,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host.read(cx).value().trim().to_owned();
        let token = self.token.read(cx).value().trim().to_owned();
        if self.busy {
            return;
        }
        if token.is_empty() {
            self.error = Some("Paste a token.".into());
            cx.notify();
            return;
        }
        self.busy = true;
        self.error = None;
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let saved = cx
                .background_spawn(async move { engine.set_github_token(&host, &token) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match saved {
                    Ok(()) => {
                        window.close_dialog(cx);
                        let _ = this.owner.update(cx, |owner, cx| {
                            owner.refresh_github(cx);
                            cx.notify();
                        });
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn buttons(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let form = cx.entity();
        v_flex()
            .w_full()
            .gap_2()
            .children(crate::dialogs::form_error(self.error.clone(), cx))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("github-token-cancel")
                            .outline()
                            .label("Cancel")
                            .accessibility_label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("github-token-save")
                            .primary()
                            .label(if self.busy {
                                "Checking\u{2026}"
                            } else {
                                "Save"
                            })
                            .accessibility_label("Save the token")
                            .disabled(self.busy)
                            .on_click(move |_, window, cx| {
                                form.update(cx, |form, cx| form.save(window, cx))
                            }),
                    ),
            )
            .into_any_element()
    }
}

impl Render for TokenForm {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let field = |label: &'static str, input: &Entity<InputState>| {
            v_flex()
                .gap_1()
                .child(div().text_xs().child(label))
                .child(Input::new(input).aria_label(label))
        };
        v_flex()
            .gap_3()
            .child(field("Host", &self.host))
            .child(field("Token", &self.token))
    }
}
