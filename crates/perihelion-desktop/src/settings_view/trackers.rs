//! Linear and Jira Cloud on "Source control & issues": the connected accounts, a key
//! for a new one, and which teams or projects each project reads.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, button::ButtonVariants as _, h_flex,
    input::InputState, menu::DropdownMenu as _, menu::PopupMenuItem, v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    SharedString, Styled as _, Task, Window, div, px,
};
use perihelion_core::ProjectId;
use perihelion_engine::{
    TrackerAccount, TrackerBinding, TrackerCredential, TrackerKind, TrackerScope,
};

use super::{Look, SettingsView, clear_input, labeled_field, read_text, setting_row};
use crate::motion::Button;

/// The form that takes a key.
#[derive(Clone, PartialEq, Eq)]
struct Form {
    kind: TrackerKind,
    /// The account a new key is for; `None` adds one.
    replace: Option<String>,
}

/// An account's teams or projects, or why they could not be read.
type Scopes = Result<Vec<TrackerScope>, SharedString>;

pub(super) struct TrackerPanel {
    key: Entity<InputState>,
    site: Entity<InputState>,
    email: Entity<InputState>,
    accounts: Vec<TrackerAccount>,
    bindings: HashMap<ProjectId, TrackerBinding>,
    scopes: HashMap<String, Scopes>,
    form: Option<Form>,
    busy: bool,
    /// Set to give up on the key being checked.
    connecting: Option<Arc<AtomicBool>>,
    /// What the last connect, disconnect or binding said.
    error: Option<SharedString>,
    /// The fields are emptied when next drawn, as that needs the window.
    saved: bool,
    _load: Task<()>,
}

impl TrackerPanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let mut field = |hint: &'static str, secret: bool| {
            cx.new(|cx| InputState::new(window, cx).placeholder(hint).masked(secret))
        };
        Self {
            key: field("Paste the key", true),
            site: field("yourteam.atlassian.net", false),
            email: field("you@example.com", false),
            accounts: Vec::new(),
            bindings: HashMap::new(),
            scopes: HashMap::new(),
            form: None,
            busy: false,
            connecting: None,
            error: None,
            saved: false,
            _load: Task::ready(()),
        }
    }
}

fn display_name(kind: TrackerKind) -> &'static str {
    match kind {
        TrackerKind::Linear => "Linear",
        TrackerKind::Jira => "Jira Cloud",
    }
}

/// The names of the bound scopes, or "Not bound".
fn bound_label(scopes: &[String], known: &[TrackerScope]) -> String {
    if scopes.is_empty() {
        return "Not bound".to_owned();
    }
    let names = scopes.iter().map(|key| {
        let scope = known.iter().find(|scope| scope.key == *key);
        scope.map_or_else(|| key.clone(), |scope| scope.name.clone())
    });
    names.collect::<Vec<_>>().join(", ")
}

/// `scopes` with `key` added or taken out.
fn toggled(scopes: &[String], key: &str) -> Vec<String> {
    let mut scopes = scopes.to_vec();
    match scopes.iter().position(|each| each == key) {
        Some(at) => {
            scopes.remove(at);
        }
        None => scopes.push(key.to_owned()),
    }
    scopes
}

impl SettingsView {
    /// Reads the accounts, then asks each tracker for its teams or projects.
    pub(super) fn refresh_trackers(&mut self, cx: &mut Context<Self>) {
        self.load_tracker_accounts();
        let engine = self.engine.clone();
        let ids: Vec<String> = self
            .trackers
            .accounts
            .iter()
            .map(|a| a.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        self.trackers._load = cx.spawn(async move |this, cx| {
            for id in ids {
                let (engine, account) = (engine.clone(), id.clone());
                let scopes = cx
                    .background_spawn(async move { engine.tracker_scopes(&account) })
                    .await;
                let scopes = scopes.map_err(|error| SharedString::from(error.to_string()));
                let stop = this
                    .update(cx, |this, cx| {
                        this.trackers.scopes.insert(id, scopes);
                        cx.notify();
                    })
                    .is_err();
                if stop {
                    return;
                }
            }
        });
    }

    fn load_tracker_accounts(&mut self) {
        match self.engine.tracker_accounts() {
            Ok(accounts) => self.trackers.accounts = accounts,
            Err(error) => self.trackers.error = Some(error.to_string().into()),
        }
        self.trackers.bindings = self
            .projects
            .iter()
            .filter_map(|project| {
                let binding = self.engine.tracker_binding(&project.id).ok()??;
                Some((project.id.clone(), binding))
            })
            .collect();
    }

    fn show_tracker_form(&mut self, form: Option<Form>, cx: &mut Context<Self>) {
        // Leaving a form gives up on what it was checking.
        if let Some(cancelled) = self.trackers.connecting.take() {
            cancelled.store(true, Ordering::SeqCst);
            self.trackers.busy = false;
        }
        self.trackers.form = form;
        self.trackers.error = None;
        // Nothing typed for one form is carried to the next.
        self.trackers.saved = true;
        cx.notify();
    }

    fn connect_tracker(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.trackers.form.clone() else {
            return;
        };
        if self.trackers.busy {
            return;
        }
        let cancelled = Arc::<AtomicBool>::default();
        self.trackers.connecting = Some(cancelled.clone());
        let credential = TrackerCredential {
            token: read_text(&self.trackers.key, cx),
            site: read_text(&self.trackers.site, cx),
            email: read_text(&self.trackers.email, cx),
            cancelled: cancelled.clone(),
        };
        self.trackers.busy = true;
        self.trackers.error = None;
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let sent = form.clone();
            let result = cx
                .background_spawn(async move {
                    engine.connect_tracker(sent.kind, &credential, sent.replace.as_deref())
                })
                .await;
            let result = result.map(drop).map_err(|error| error.to_string());
            let _ = this.update(cx, |this, cx| {
                this.tracker_connected(&cancelled, result, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Takes in how checking a key ended.
    fn tracker_connected(
        &mut self,
        cancelled: &AtomicBool,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        // Given up on: the form on screen is left as it is.
        if cancelled.load(Ordering::SeqCst) {
            // Saved a moment before Cancel: the list says so.
            if result.is_ok() {
                self.refresh_trackers(cx);
            }
            return;
        }
        self.trackers.busy = false;
        match result {
            Ok(()) => {
                self.show_tracker_form(None, cx);
                self.refresh_trackers(cx);
            }
            Err(error) => self.trackers.error = Some(error.into()),
        }
        cx.notify();
    }

    /// Runs `change` off the UI thread (it may touch the Keychain) and reads again.
    fn change_trackers(
        &mut self,
        change: impl FnOnce(perihelion_engine::Engine) -> perihelion_engine::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        self.trackers.error = None;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { change(engine) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.trackers.error = Some(error.to_string().into());
                }
                this.load_tracker_accounts();
                cx.notify();
            });
        })
        .detach();
    }

    /// Clears the fields of a form that was saved or closed.
    pub(super) fn clear_saved_tracker_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.trackers.saved) {
            for input in [
                &self.trackers.key,
                &self.trackers.site,
                &self.trackers.email,
            ] {
                clear_input(&input.clone(), window, cx);
            }
        }
    }

    /// One row per tracker, its form, its accounts and what each project reads.
    pub(super) fn tracker_account_rows(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let danger = cx.theme().danger;
        for kind in [TrackerKind::Linear, TrackerKind::Jira] {
            let accounts: Vec<&TrackerAccount> = self
                .trackers
                .accounts
                .iter()
                .filter(|account| account.kind == kind)
                .collect();
            let note = match (kind, accounts.is_empty()) {
                (TrackerKind::Linear, true) => {
                    "Not connected. A personal API key is kept in the keychain."
                }
                (TrackerKind::Jira, true) => {
                    "Not connected. Takes your site, account email and an API token, kept in the keychain."
                }
                _ => "Connected. Bind teams or projects below to list their issues.",
            };
            let (label, name, id) = match (kind, accounts.is_empty()) {
                (TrackerKind::Linear, true) => ("Connect", "Connect Linear", "connect-linear"),
                (TrackerKind::Linear, false) => {
                    ("Add account", "Add a Linear account", "connect-linear")
                }
                (TrackerKind::Jira, true) => ("Connect", "Connect Jira Cloud", "connect-jira"),
                (TrackerKind::Jira, false) => {
                    ("Add account", "Add a Jira Cloud account", "connect-jira")
                }
            };
            let add = Button::new(id)
                .outline()
                .small()
                .label(label)
                .accessibility_label(name)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let form = Form {
                        kind,
                        replace: None,
                    };
                    this.show_tracker_form(Some(form), cx);
                }));
            rows.push(setting_row(
                look,
                display_name(kind),
                Some(note.into()),
                add,
            ));
            if self.trackers.form.as_ref().is_some_and(|f| f.kind == kind) {
                rows.push(self.tracker_form(look, kind, cx));
            }
            for account in accounts {
                rows.extend(self.tracker_account(look, account, cx));
            }
        }
        if let Some(error) = self.trackers.error.clone()
            && self.trackers.form.is_none()
        {
            rows.push(
                div()
                    .px_4()
                    .py_2()
                    .text_xs()
                    .text_color(danger)
                    .child(error)
                    .into_any_element(),
            );
        }
        rows
    }

    fn tracker_form(&self, look: &Look, kind: TrackerKind, cx: &mut Context<Self>) -> AnyElement {
        let (key_label, help) = match kind {
            TrackerKind::Linear => (
                "Personal API key",
                "https://linear.app/settings/account/security",
            ),
            TrackerKind::Jira => (
                "API token",
                "https://id.atlassian.com/manage-profile/security/api-tokens",
            ),
        };
        let mut fields = h_flex().flex_wrap().items_end().gap_2p5();
        if kind == TrackerKind::Jira {
            fields = fields
                .child(labeled_field(look, "Site", &self.trackers.site))
                .child(labeled_field(look, "Email", &self.trackers.email));
        }
        let fields = fields.child(labeled_field(look, key_label, &self.trackers.key));
        let busy = self.trackers.busy;
        let danger = cx.theme().danger;
        v_flex()
            .px_4()
            .py_3()
            .gap_2()
            .child(fields)
            .children(
                self.trackers
                    .error
                    .clone()
                    .map(|error| div().text_xs().text_color(danger).child(error)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("tracker-save")
                            .primary()
                            .small()
                            .label(if busy { "Checking\u{2026}" } else { "Save" })
                            .accessibility_label("Save the key")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.connect_tracker(cx))),
                    )
                    .child(
                        Button::new("tracker-cancel")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .accessibility_label("Cancel")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.show_tracker_form(None, cx)),
                            ),
                    )
                    .child(
                        Button::new("tracker-help")
                            .ghost()
                            .small()
                            .label("Create one")
                            .accessibility_label("Create a key in the browser")
                            .on_click(move |_, _, cx| cx.open_url(help)),
                    ),
            )
            .into_any_element()
    }

    /// The account's row and, once its teams or projects are read, a picker per project.
    fn tracker_account(
        &self,
        look: &Look,
        account: &TrackerAccount,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let kind = account.kind;
        let id = account.id.clone();
        let scopes = self.trackers.scopes.get(&id);
        let status = match scopes {
            None => Some(("Checking\u{2026}".into(), look.muted)),
            Some(Err(error)) => Some((error.clone(), cx.theme().danger)),
            Some(Ok(_)) => None,
        };
        let who = format!("{} \u{b7} {}", account.name, account.site);
        let replace =
            {
                let form = Form {
                    kind,
                    replace: Some(id.clone()),
                };
                Button::new(SharedString::from(format!("tracker-replace-{id}")))
                    .ghost()
                    .small()
                    .label("Replace key")
                    .accessibility_label(format!("Replace the key of {who}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_tracker_form(Some(form.clone()), cx)
                    }))
            };
        let remove = {
            let id = id.clone();
            Button::new(SharedString::from(format!("tracker-disconnect-{id}")))
                .ghost()
                .small()
                .label("Disconnect")
                .accessibility_label(format!("Disconnect {who}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let id = id.clone();
                    this.change_trackers(move |engine| engine.disconnect_tracker(&id), cx);
                }))
        };
        let mut rows = vec![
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
                        .child(div().text_sm().child(who.clone()))
                        .children(
                            status
                                .map(|(text, color)| div().text_xs().text_color(color).child(text)),
                        ),
                )
                .child(replace)
                .child(remove)
                .into_any_element(),
        ];
        let Some(Ok(scopes)) = scopes else {
            return rows;
        };
        for (ix, project) in self.projects.iter().enumerate() {
            let bound = self
                .trackers
                .bindings
                .get(&project.id)
                .filter(|binding| binding.account == id)
                .map_or_else(Vec::new, |binding| binding.scopes.clone());
            let shown = bound_label(&bound, scopes);
            let noun = kind.scope_noun();
            let label = format!("{} {noun} for {}", kind.name(), project.name);
            let view = cx.weak_entity();
            let (account, project_id) = (id.clone(), project.id.clone());
            let options = scopes.clone();
            let pick = Button::new(SharedString::from(format!("tracker-bind-{id}-{ix}")))
                .outline()
                .small()
                .max_w(px(260.))
                .label(shown)
                .accessibility_label(label)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    options.iter().fold(
                        menu.scrollable(true).min_w(px(200.)).max_h(px(320.)),
                        |menu, scope| {
                            let next = toggled(&bound, &scope.key);
                            let view = view.clone();
                            let (account, project) = (account.clone(), project_id.clone());
                            menu.item(
                                PopupMenuItem::new(format!("{} ({})", scope.name, scope.key))
                                    .checked(bound.contains(&scope.key))
                                    .on_click(move |_, _, cx| {
                                        let (account, project) = (account.clone(), project.clone());
                                        let next = next.clone();
                                        let _ = view.update(cx, |this, cx| {
                                            this.change_trackers(
                                                move |engine| {
                                                    engine.bind_tracker(&project, &account, next)
                                                },
                                                cx,
                                            );
                                        });
                                    }),
                            )
                        },
                    )
                });
            rows.push(
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .text_sm()
                            .truncate()
                            .child(project.name.clone()),
                    )
                    .child(pick)
                    .into_any_element(),
            );
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, base::Root, size};
    use perihelion_engine::Engine;

    use super::*;

    #[test]
    fn picking_a_bound_scope_again_takes_it_out() {
        let one = toggled(&[], "ENG");
        assert_eq!(one, ["ENG"]);
        assert_eq!(toggled(&one, "OPS"), ["ENG", "OPS"]);
        assert!(toggled(&one, "ENG").is_empty());
        let known = [TrackerScope {
            key: "ENG".into(),
            name: "Engineering".into(),
        }];
        assert_eq!(
            bound_label(&toggled(&one, "OPS"), &known),
            "Engineering, OPS"
        );
        assert_eq!(bound_label(&[], &known), "Not bound");
    }

    #[gpui_kit::test]
    fn cancel_gives_up_and_a_late_answer_changes_nothing(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        cx.open_window(size(px(900.), px(740.)), |window, app| {
            let settings = app.new(|cx| SettingsView::new_unprobed(engine, None, window, cx));
            view = Some(settings.clone());
            Root::new(settings, window, app)
        });
        let form = |kind| Form {
            kind,
            replace: None,
        };
        view.unwrap().update(cx, |view, cx| {
            view.show_tracker_form(Some(form(TrackerKind::Jira)), cx);
            let checking = Arc::<AtomicBool>::default();
            view.trackers.connecting = Some(checking.clone());
            view.trackers.busy = true;
            view.show_tracker_form(None, cx);
            assert!(checking.load(Ordering::SeqCst) && !view.trackers.busy);
            view.show_tracker_form(Some(form(TrackerKind::Linear)), cx);
            view.trackers.saved = false;
            for answer in [Ok(()), Err("late".to_owned())] {
                view.tracker_connected(&checking, answer, cx);
                assert!(view.trackers.form == Some(form(TrackerKind::Linear)));
                assert!(view.trackers.error.is_none() && !view.trackers.saved);
            }
        });
    }
}
