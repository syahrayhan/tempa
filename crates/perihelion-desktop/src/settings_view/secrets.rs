//! Settings, Secrets: the 1Password account `op://` references are read from,
//! and the secrets Perihelion keeps, by name only. T3 Code has the providers on
//! a page of the same name. No value is ever read here.

use std::cell::OnceCell;

use gpui_kit::component::input::Input;
use perihelion_engine::{SavedSecret, SecretProvider};

use super::*;

/// What the page holds between two draws.
pub(super) struct SecretsPage {
    name: Entity<InputState>,
    account: Entity<InputState>,
    reference: Entity<InputState>,
    /// The saved secrets, read at their first draw after [`Self::forget_saved`].
    saved: OnceCell<std::result::Result<Vec<SavedSecret>, String>>,
    /// What the last Check said.
    checked: Option<SharedString>,
    _check: Task<()>,
}

impl SecretsPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        Self {
            name: new_input(window, cx, "Name, such as Work", ""),
            account: new_input(window, cx, "Account, from `op account list`", ""),
            reference: new_input(window, cx, "op://vault/item/field", ""),
            saved: OnceCell::new(),
            checked: None,
            _check: Task::ready(()),
        }
    }

    /// Has the next draw read the saved secrets again.
    pub(super) fn forget_saved(&mut self) {
        self.saved.take();
    }
}

fn field(input: &Entity<InputState>, label: &'static str, width: f32) -> gpui_kit::Div {
    div()
        .w(px(width))
        .child(Input::new(input).small().aria_label(label))
}

impl SettingsView {
    pub(super) fn secrets_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        vec![
            self.section(&look, Group::SecretProviders, self.provider_rows(&look, cx)),
            self.section(&look, Group::SavedSecrets, self.saved_secret_rows(&look)),
        ]
    }

    fn provider_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let note = "Paste a reference like op://vault/item/field into any field that takes a \
                    key or token. The op command reads the value when it is needed; Perihelion \
                    keeps only the reference.";
        let Some(provider) = &self.settings.secret_provider else {
            let add = h_flex()
                .gap_2()
                .flex_wrap()
                .child(field(&self.secrets.name, "Provider name", 160.))
                .child(field(&self.secrets.account, "1Password account", 220.))
                .child(
                    Button::new("add-secret-provider")
                        .outline()
                        .small()
                        .label("Add provider")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let provider = SecretProvider {
                                name: read_text(&this.secrets.name, cx),
                                account: read_text(&this.secrets.account, cx),
                            };
                            if this.put_secret_provider(Some(provider), cx) {
                                clear_input(&this.secrets.name, window, cx);
                                clear_input(&this.secrets.account, window, cx);
                            }
                        })),
                );
            return vec![setting_row(look, "1Password", Some(note.into()), add)];
        };
        let actions = h_flex()
            .gap_2()
            .child(
                Button::new("refresh-secrets")
                    .outline()
                    .small()
                    .label("Refresh")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.engine.refresh_secret_references();
                        this.status = Some("Secrets are read again at their next use.".into());
                        cx.notify();
                    })),
            )
            .child(
                Button::new("remove-secret-provider")
                    .ghost()
                    .small()
                    .label("Remove")
                    .accessibility_label(format!("Remove {}", provider.name))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.put_secret_provider(None, cx);
                    })),
            );
        let account = format!("{}: {}. {note}", provider.name, provider.account);
        let check = h_flex()
            .gap_2()
            .flex_wrap()
            .child(field(&self.secrets.reference, "Secret reference", 260.))
            .child(
                Button::new("check-secret")
                    .outline()
                    .small()
                    .label("Check")
                    .on_click(cx.listener(|this, _, _, cx| this.check_reference(cx))),
            );
        vec![
            setting_row(look, "1Password", Some(account.into()), actions),
            setting_row(
                look,
                "Check a reference",
                Some(self.secrets.checked.clone().unwrap_or_else(|| {
                    "Reads it once to see that it works, and shows no value.".into()
                })),
                check,
            ),
        ]
    }

    fn put_secret_provider(
        &mut self,
        provider: Option<SecretProvider>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.secrets.checked = None;
        self.secrets.forget_saved();
        let done = match self.engine.set_secret_provider(provider) {
            Ok(saved) => {
                let provider = saved.secret_provider;
                self.adopt_saved(|s| s.secret_provider.clone_from(&provider), cx);
                self.notice = None;
                true
            }
            Err(error) => {
                self.notice = Some(error.to_string().into());
                false
            }
        };
        cx.notify();
        done
    }

    fn check_reference(&mut self, cx: &mut Context<Self>) {
        let reference = read_text(&self.secrets.reference, cx);
        let engine = self.engine.clone();
        self.secrets.checked = Some("Reading…".into());
        // Off the UI thread: 1Password may wait for an unlock.
        self.secrets._check = cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move { engine.check_secret_reference(&reference) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.secrets.checked = Some(match read {
                    Ok(()) => "The secret was read.".into(),
                    Err(error) => error.to_string().into(),
                });
                cx.notify();
            });
        });
        cx.notify();
    }

    fn saved_secret_rows(&self, look: &Look) -> Vec<AnyElement> {
        let note = |text: String| {
            div()
                .px_4()
                .py_3()
                .text_xs()
                .text_color(look.muted)
                .child(text)
                .into_any_element()
        };
        let saved = self.secrets.saved.get_or_init(|| {
            self.engine
                .saved_secrets()
                .map_err(|error| error.to_string())
        });
        match saved {
            Ok(saved) if saved.is_empty() => vec![note("No secrets saved.".into())],
            Ok(saved) => saved
                .iter()
                .map(|secret| {
                    h_flex()
                        .px_4()
                        .py_2()
                        .gap_3()
                        .justify_between()
                        .child(div().text_sm().child(secret.name.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(look.muted)
                                .child(secret.owner.clone()),
                        )
                        .into_any_element()
                })
                .chain([note(
                    "Values are in the macOS Keychain. Change or remove each where it is set."
                        .into(),
                )])
                .collect(),
            Err(error) => vec![note(error.clone())],
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::Root;
    use gpui_kit::test::TestWindowExt as _;

    use super::*;

    #[gpui_kit::test]
    fn the_secrets_page_adds_and_removes_the_1password_account(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(gpui_kit::size(px(1200.), px(740.)), |window, app| {
            let settings =
                app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(settings.clone());
            Root::new(settings, window, app)
        });
        let (view, window) = (view.unwrap(), gpui_kit::AnyWindowHandle::from(window));
        let mut frame = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };

        frame(&|w, app| {
            view.update(app, |view, cx| {
                view.select_tab(SettingsTab::Secrets, w, cx);
                view.secrets
                    .name
                    .update(cx, |input, cx| input.set_value("Work", w, cx));
                view.secrets
                    .account
                    .update(cx, |input, cx| input.set_value("my.1password.com", w, cx));
            });
            w.render_frame(app);
            w.click("add-secret-provider", app);
        });
        let saved = engine.settings().unwrap().secret_provider.unwrap();
        assert_eq!(
            (saved.name.as_str(), saved.account.as_str()),
            ("Work", "my.1password.com")
        );

        frame(&|w, app| w.click("remove-secret-provider", app));
        assert_eq!(engine.settings().unwrap().secret_provider, None);
    }

    #[gpui_kit::test]
    fn saved_secrets_are_read_when_the_page_opens_and_not_at_every_draw(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(gpui_kit::size(px(1200.), px(740.)), |window, app| {
            let settings =
                app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(settings.clone());
            Root::new(settings, window, app)
        });
        let (view, window) = (view.unwrap(), gpui_kit::AnyWindowHandle::from(window));
        let shown = |cx: &mut gpui_kit::TestAppContext, open: bool| {
            cx.update_window(window, |_, window, app| {
                if open {
                    view.update(app, |view, cx| {
                        view.select_tab(SettingsTab::Secrets, window, cx)
                    });
                } else {
                    view.update(app, |_, cx| cx.notify());
                }
                window.render_frame(app);
                view.read(app)
                    .secrets
                    .saved
                    .get()
                    .unwrap()
                    .clone()
                    .unwrap()
                    .len()
            })
            .unwrap()
        };
        assert_eq!(shown(cx, true), 0);
        engine
            .set_otlp_header("Authorization", "Bearer fixture")
            .unwrap();
        assert_eq!(shown(cx, false), 0, "a draw reads nothing");
        assert_eq!(shown(cx, true), 1);
    }
}
