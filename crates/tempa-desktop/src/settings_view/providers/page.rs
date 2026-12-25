//! Settings → Providers, laid out like T3 Code's: the providers in a list and
//! the picked one's settings beside it, or under it on a narrow page.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gpui_kit::component::{ActiveTheme as _, ElementExt as _, switch::Switch};
use gpui_kit::{App, FocusHandle, KeyDownEvent, ScrollHandle, StatefulInteractiveElement as _};

use super::super::provider_instance::ProviderInstancePanel;
use super::super::{Found, Sections, Target, disclosure, labeled_field, setting_row};
use super::*;

/// The list and the detail stand side by side from this width (48rem).
const WIDE_FROM: f32 = 768.;
const LIST_W: f32 = 272.;
const REMOVED_REASON: &str = "This provider was removed, so nothing here can be saved.";
/// The row under the providers. No agent has this id.
const ADD: &str = "add-provider";

/// What the page shows.
#[derive(Default)]
pub(in crate::settings_view) struct ProviderPage {
    /// An agent id or [`ADD`]; `None` is the first row.
    picked: Option<String>,
    /// The agent whose forms are shown.
    loaded: Option<String>,
    /// The unsaved forms of the agents that are not shown.
    pub(in crate::settings_view) drafts: HashMap<String, ProviderInstancePanel>,
    /// Agents removed elsewhere that keep their row for their unsaved forms.
    removed: HashSet<String>,
    /// Agents whose environment is being written.
    pub(in crate::settings_view) saving_env: HashSet<String>,
    /// The row the keyboard moved to on a narrow page, to scroll into view.
    reveal_row: Option<(String, Rc<Cell<bool>>)>,
    rows: HashMap<String, FocusHandle>,
    narrow: Rc<Cell<bool>>,
    viewport_h: f32,
    list_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
    /// Set once the sign-in card has been scrolled into view.
    sign_in_reached: Rc<Cell<bool>>,
}

impl ProviderPage {
    pub(super) fn pick(&mut self, id: String) {
        if self.picked.as_ref() != Some(&id) {
            self.detail_scroll = ScrollHandle::new();
        }
        self.picked = Some(id);
    }

    pub(in crate::settings_view) fn reveal_sign_in(&mut self) {
        self.sign_in_reached = Rc::default();
    }
}

/// How the dot of a row reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Ready,
    Warning,
    Neutral,
}

impl Tone {
    fn color(self, look: &Look, cx: &App) -> gpui_kit::Hsla {
        match self {
            Self::Ready => look.added,
            Self::Warning => cx.theme().warning,
            Self::Neutral => look.muted,
        }
    }
}

/// A titled group of the detail pane: hairlines from edge to edge, no card.
fn flat_section(look: &Look, group: Group, rows: Vec<AnyElement>) -> AnyElement {
    let border = look.border;
    let body = v_flex().children(
        rows.into_iter()
            .map(|row| div().border_t_1().border_color(border).child(row)),
    );
    section_with_action(look, group.title(), None, body.into_any_element())
}

impl SettingsView {
    fn is_builtin(&self, agent: &AgentChoice) -> bool {
        !agent.offline
            && !self.page.removed.contains(&agent.id)
            && !self.custom_providers.iter().any(|c| c.id == agent.id)
    }

    /// Keeps the row of an agent that another part of the app removed, while
    /// this view holds forms for it. `before` is the list until now.
    pub(in crate::settings_view) fn keep_removed(&mut self, before: Vec<AgentChoice>) {
        self.page.removed.clear();
        for agent in before {
            let held = self.page.loaded.as_ref() == Some(&agent.id)
                || self.page.drafts.contains_key(&agent.id);
            if held && !self.agents.iter().any(|a| a.id == agent.id) {
                self.page.removed.insert(agent.id.clone());
                self.agents.push(agent);
            }
        }
    }

    /// Drops the forms of a provider this view removed.
    pub(super) fn forget_forms(&mut self, id: &str) {
        self.page.drafts.remove(id);
        if self.page.loaded.as_deref() == Some(id) {
            self.page.loaded = None;
            self.instance.provider = None;
            self.instance.override_provider = None;
        }
    }

    /// Whether the forms shown are of a provider that was removed.
    pub(in crate::settings_view) fn form_removed(&self) -> bool {
        let shown = self.instance.provider.as_ref();
        shown.is_some_and(|id| self.page.removed.contains(id))
    }

    /// Why the Save next to it is off.
    pub(in crate::settings_view) fn removed_reason(&self, look: &Look) -> Option<AnyElement> {
        self.form_removed().then(|| {
            div()
                .text_xs()
                .text_color(look.muted)
                .child(REMOVED_REASON)
                .into_any_element()
        })
    }

    /// Forgets what was typed for a removed provider and closes its page.
    fn discard_removed(&mut self, id: &str, cx: &mut Context<Self>) {
        self.forget_forms(id);
        self.page.removed.remove(id);
        self.agents.retain(|a| a.id != id);
        self.notice = None;
        cx.notify();
    }

    /// The agents in the order of the list: installed first.
    fn listed(&self) -> Vec<&AgentChoice> {
        let mut agents: Vec<&AgentChoice> = self.agents.iter().collect();
        agents.sort_by_key(|agent| {
            let facts = self.agent_facts(agent);
            // Saved accounts stay in reach when an adapter leaves PATH.
            let last = facts.accounts.is_empty()
                && listed_last(&agent.id, agent.offline, facts.unavailable);
            (last, agent.offline)
        });
        agents
    }

    fn row_ids(&self) -> Vec<String> {
        let ids = self.listed().into_iter().map(|a| a.id.clone());
        ids.chain([ADD.to_owned()]).collect()
    }

    /// The picked row, or the first one when it is gone.
    fn shown_id(&self) -> String {
        match &self.page.picked {
            Some(id) if id == ADD || self.agents.iter().any(|a| &a.id == id) => id.clone(),
            _ => self.row_ids().swap_remove(0),
        }
    }

    /// Picks the provider of an agent id or provider scope.
    pub(crate) fn show_provider(&mut self, scope: &str, cx: &mut Context<Self>) {
        let id = scope.split('@').next().unwrap_or(scope);
        self.page.pick(id.to_owned());
        cx.notify();
    }

    /// Picks a provider that has what a search result leads to.
    pub(in crate::settings_view) fn reveal_provider(&mut self, found: Found) {
        let hidden = !self.settings.hidden_skills.is_empty();
        let fits = |agent: &AgentChoice| match found.group {
            Group::Runtime => {
                let compact = agent.id == "claude-code";
                let skills = hidden && !agent.offline;
                match found.title {
                    "Auto-compact window" => compact,
                    "Hidden skills" => skills,
                    _ => compact || skills,
                }
            }
            Group::Overrides if found.title == "Command" => {
                !agent.offline && !self.is_builtin(agent)
            }
            Group::Overrides => self.is_builtin(agent),
            Group::Accounts if found.title == "Terminal account" => {
                self.is_builtin(agent) && !is_managed_provider(&agent.id)
            }
            Group::Accounts => supports_accounts(&agent.id),
            // Every provider has a status.
            Group::Providers => true,
            _ => !agent.offline,
        };
        let in_detail = match found.group {
            Group::Custom | Group::Registry => return self.page.pick(ADD.to_owned()),
            // "Status" is a row of a provider; the section's own name is not.
            Group::Providers => found.title != found.group.title(),
            Group::Accounts
            | Group::Overrides
            | Group::Environment
            | Group::Models
            | Group::Runtime => true,
            _ => false,
        };
        let shown = self.shown_id();
        if !in_detail || self.agents.iter().any(|a| a.id == shown && fits(a)) {
            return;
        }
        let other = self.listed().into_iter().find(|a| fits(a));
        match other.map(|a| a.id.clone()) {
            Some(id) => self.page.pick(id),
            // Nothing has it: the top.
            None => self.page.detail_scroll = ScrollHandle::new(),
        }
    }

    /// Before the page draws: a focus handle per row, and the forms of the
    /// shown agent.
    pub(in crate::settings_view) fn sync_provider_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.page.viewport_h = window.viewport_size().height.into();
        // A removed agent leaves once nothing typed for it is left.
        if let Some(id) = self.page.loaded.clone()
            && self.page.removed.contains(&id)
            && !self.instance.typed(cx)
        {
            self.agents.retain(|a| a.id != id);
            self.page.removed.remove(&id);
        }
        for id in self.row_ids() {
            self.page
                .rows
                .entry(id)
                .or_insert_with(|| cx.focus_handle());
        }
        let shown = self.shown_id();
        let agent = (shown != ADD).then_some(&shown);
        if agent.is_some() {
            // The order of the list can change; the shown agent must not.
            self.page.picked = Some(shown.clone());
        }
        if self.page.loaded.as_ref() == agent {
            return;
        }
        // Leaving an agent: what is unsaved on its page waits for the return.
        let draft = agent.and_then(|id| self.page.drafts.remove(id));
        let restored = draft.is_some();
        let next = draft.unwrap_or_else(|| ProviderInstancePanel::new(window, cx));
        let previous = std::mem::replace(&mut self.instance, next);
        if let Some(id) = self.page.loaded.take()
            && previous.typed(cx)
        {
            self.page.drafts.insert(id, previous);
        }
        if shown == ADD {
            return;
        }
        if restored {
            self.rebase_forms(window, cx);
        } else {
            if self
                .agents
                .iter()
                .any(|a| a.id == shown && self.is_builtin(a))
            {
                self.select_override_provider(&shown, window, cx);
            }
            self.select_instance(&shown, window, cx);
        }
        self.page.loaded = Some(shown);
    }

    #[cfg(test)]
    pub(crate) fn shown_provider(&self) -> String {
        self.shown_id()
    }

    /// The one status line of an agent.
    fn row_status(&self, agent: &AgentChoice, facts: &AgentFacts) -> (Tone, String) {
        let say = |tone, text: &str| (tone, text.to_owned());
        if self.page.removed.contains(&agent.id) {
            return say(Tone::Warning, "Removed");
        }
        if agent.offline {
            return say(Tone::Neutral, "Works offline");
        }
        if !agent.enabled {
            return say(Tone::Neutral, "Disabled");
        }
        if facts.unavailable {
            return say(Tone::Neutral, "Not installed");
        }
        let account_keys: Vec<String> = facts
            .accounts
            .iter()
            .map(|a| auth_key(&agent.id, Some(&a.id)))
            .collect();
        let mut keys = account_keys.iter().chain([&facts.key]);
        if keys.clone().any(|k| self.signing_out.contains(k)) {
            return say(Tone::Neutral, "Signing out…");
        }
        if keys.any(|k| self.probing.contains(k)) {
            return say(Tone::Neutral, "Checking…");
        }
        if self.release(&agent.id).is_some_and(|r| r.is_newer()) {
            return say(Tone::Warning, "Update available");
        }
        let signed_in = |status: Option<&AuthStatus>| {
            let email = status.and_then(extract_email);
            match (email, status) {
                (Some(email), _) => format!("Signed in as {email}"),
                (None, Some(status)) => status_label(status),
                (None, None) => "Signed in".to_owned(),
            }
        };
        // The account new chats run on, else any that is signed in.
        let active = agent.account.as_ref().map(|a| &a.id);
        let account = facts
            .accounts
            .iter()
            .filter(|a| {
                let key = auth_key(&agent.id, Some(&a.id));
                is_signed_in(self.auth.get(&key).map(|p| &p.status))
            })
            .max_by_key(|a| Some(&a.id) == active);
        let terminal = facts.status.as_ref().filter(|_| !facts.managed);
        if is_signed_in(terminal) {
            return (Tone::Ready, signed_in(terminal));
        }
        if let Some(account) = account {
            let status = self.auth.get(&auth_key(&agent.id, Some(&account.id)));
            let email = status.and_then(|p| extract_email(&p.status));
            let name = email
                .filter(|_| is_default_account_label(&account.label))
                .unwrap_or_else(|| account.label.clone());
            return (Tone::Ready, format!("Signed in as {name}"));
        }
        match terminal {
            _ if facts.managed && facts.accounts.is_empty() => {
                say(Tone::Warning, "No Tempa accounts")
            }
            _ if facts.managed => say(Tone::Warning, "Signed out"),
            Some(status @ AuthStatus::SignedOut) => (Tone::Warning, status_label(status)),
            Some(status) => (Tone::Neutral, status_label(status)),
            None => say(Tone::Neutral, "Account status not reported"),
        }
    }

    /// The installed version, when a release check or the registry knows it.
    fn version(&self, id: &str) -> Option<String> {
        let checked = self.release(id).and_then(|r| r.installed.as_ref());
        checked.map(|v| format!("v{v}")).or_else(|| {
            let entry = self.registry_entry(id)?;
            entry.installed_version.as_ref().map(|v| format!("v{v}"))
        })
    }

    fn registry_entry(&self, id: &str) -> Option<&tempa_engine::RegistryEntry> {
        self.registry
            .entries
            .iter()
            .find(|e| tempa_engine::registry_provider_id(&e.agent.id) == id)
    }

    fn render_list_row(
        &self,
        agent: &AgentChoice,
        picked: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Button {
        let facts = self.agent_facts(agent);
        let (tone, status) = self.row_status(agent, &facts);
        let name = display_name(agent);
        let id = agent.id.clone();
        let unsaved = self.page.drafts.contains_key(&id);
        let label = if unsaved {
            format!("{name}, {status}, unsaved changes")
        } else {
            format!("{name}, {status}")
        };
        Button::new(SharedString::from(format!("provider-row-{id}")))
            .ghost()
            .flex_none()
            .w_full()
            .h_auto()
            .min_h(px(64.))
            .px_4()
            .py_3()
            .rounded_none()
            .accessibility_label(label)
            .toggled(picked)
            .when(picked, |b| b.bg(look.active))
            .when_some(self.page.rows.get(&id), |b, focus| b.track_focus(focus))
            .on_click(cx.listener(move |this, _, window, cx| this.pick_row(&id, window, cx)))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_3()
                    .items_start()
                    .child(crate::workspace::provider_mark(
                        &agent.provider,
                        16.,
                        look.muted,
                    ))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .gap_2()
                                    .items_center()
                                    .child(div().text_sm().font_medium().truncate().child(name))
                                    .when_some(self.version(&agent.id), |line, version| {
                                        line.child(
                                            div()
                                                .flex_none()
                                                .text_xs()
                                                .font_family(look.mono.clone())
                                                .text_color(look.muted)
                                                .child(version),
                                        )
                                    })
                                    .when(unsaved, |line| {
                                        line.child(
                                            div()
                                                .ml_auto()
                                                .flex_none()
                                                .text_xs()
                                                .text_color(cx.theme().warning)
                                                .child("Unsaved"),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_none()
                                            .size(px(6.))
                                            .rounded_full()
                                            .bg(tone.color(look, cx)),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(look.muted)
                                            .child(status),
                                    ),
                            ),
                    ),
            )
    }

    /// The row's switch: off keeps the instance out of every picker.
    fn enable_switch(&self, agent: &AgentChoice, cx: &mut Context<Self>) -> AnyElement {
        let scope = agent.provider_scope();
        let provider = agent.provider.clone();
        Switch::new(SharedString::from(format!("provider-enable-{}", agent.id)))
            .accessibility_label(format!("Enable {}", display_name(agent)))
            .checked(agent.enabled)
            .on_click(cx.listener(move |this, on: &bool, _, cx| {
                this.set_enabled(&scope, &provider, *on, cx)
            }))
            .into_any_element()
    }

    fn set_enabled(&mut self, scope: &str, provider: &str, on: bool, cx: &mut Context<Self>) {
        match self.engine.set_instance_enabled(scope, on) {
            Ok(_) => {
                self.notice = None;
                self.custom_providers = self.engine.custom_providers().unwrap_or_default();
                self.adopt_instances(cx);
                self.refresh_agents();
                if on {
                    self.probe_provider(provider, cx);
                }
                cx.emit(SettingsEvent::ProvidersChanged);
            }
            Err(error) => {
                self.notice = Some(format!("Couldn't switch the provider: {error}").into());
            }
        }
        cx.notify();
    }

    /// A click leaves the keyboard on the row, so the arrows work from there.
    fn pick_row(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.page.pick(id.to_owned());
        if let Some(focus) = self.page.rows.get(id) {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// Up and Down move the keyboard through the rows; Enter picks.
    fn move_row(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.row_ids();
        let focused = |id: &String| self.page.rows.get(id).is_some_and(|f| f.is_focused(window));
        let shown = self.shown_id();
        let at = ids
            .iter()
            .position(focused)
            .or_else(|| ids.iter().position(|id| *id == shown))
            .unwrap_or(0);
        let next = if down {
            (at + 1).min(ids.len() - 1)
        } else {
            at.saturating_sub(1)
        };
        if let Some(focus) = self.page.rows.get(&ids[next]) {
            focus.focus(window, cx);
        }
        // Side by side the list scrolls; on a narrow page the page does.
        if self.page.narrow.get() {
            self.page.reveal_row = Some((ids[next].clone(), Rc::default()));
        } else {
            self.page.list_scroll.scroll_to_item(next);
        }
        cx.notify();
    }

    fn render_provider_list(&self, shown: &str, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<(Button, Option<AnyElement>)> = self
            .listed()
            .into_iter()
            .map(|agent| {
                let row = self.render_list_row(agent, agent.id == shown, look, cx);
                let switch = (!agent.offline).then(|| self.enable_switch(agent, cx));
                (row, switch)
            })
            .collect();
        let add = Button::new(ADD)
            .ghost()
            .flex_none()
            .w_full()
            .h_auto()
            .px_4()
            .py_3()
            .rounded_none()
            .accessibility_label("Add provider")
            .toggled(shown == ADD)
            .when(shown == ADD, |b| b.bg(look.active))
            .when_some(self.page.rows.get(ADD), |b, focus| b.track_focus(focus))
            .on_click(cx.listener(|this, _, window, cx| this.pick_row(ADD, window, cx)))
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .text_color(look.muted)
                    .child(Icon::new(IconName::Plus).small())
                    .child(div().text_sm().child("Add provider")),
            );
        rows.push((add, None));
        let border = look.border;
        // The card clips to its box, not to its corners: the fills round themselves.
        let corner = look.radius - px(1.);
        let narrow = self.page.narrow.get();

        let ids = self.row_ids();
        let reveal = self
            .page
            .reveal_row
            .as_ref()
            .filter(|_| narrow)
            .map(|(id, reached)| {
                let target = Target {
                    title: "",
                    scroll: self.scroll.clone(),
                    reached: reached.clone(),
                };
                (id.clone(), target)
            });

        v_flex()
            .id("provider-list")
            .w_full()
            .bg(look.bg.opacity(0.45))
            .rounded_tl(corner)
            .when(narrow, |list| list.rounded_tr(corner))
            .when(!narrow, |list| {
                list.rounded_bl(corner)
                    .h_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.page.list_scroll)
            })
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let down = match event.keystroke.key.as_str() {
                    "down" => true,
                    "up" => false,
                    _ => return,
                };
                this.move_row(down, window, cx);
                cx.stop_propagation();
            }))
            .children(rows.into_iter().enumerate().map(|(ix, (row, switch))| {
                let row = row.when(ix == 0, |row| {
                    row.rounded_tl(corner)
                        .when(narrow, |row| row.rounded_tr(corner))
                });
                let target = reveal
                    .as_ref()
                    .filter(|(id, _)| ids.get(ix) == Some(id))
                    .map(|(_, target)| target.clone());
                div()
                    .flex_none()
                    .when(ix > 0, |d| d.border_t_1().border_color(border))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .child(div().flex_1().min_w_0().child(row))
                            .when_some(switch, |line, switch| {
                                line.child(div().flex_none().pr_3().child(switch))
                            }),
                    )
                    .when_some(target, |d, target| {
                        d.on_prepaint(move |bounds, window, _| target.reach(bounds, window))
                    })
            }))
            .into_any_element()
    }

    /// The running sign-in, scrolled into view when it starts.
    fn sign_in_card(
        &self,
        scroll: &ScrollHandle,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let card = self.render_active_auth_terminal(look, cx)?;
        let target = Target {
            title: "",
            scroll: scroll.clone(),
            reached: self.page.sign_in_reached.clone(),
        };
        Some(
            div()
                .child(card)
                .on_prepaint(move |bounds, window, _| target.reach(bounds, window))
                .into_any_element(),
        )
    }

    /// Name, status, version and the update action.
    fn status_block(
        &self,
        agent: &AgentChoice,
        facts: &AgentFacts,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (_, status) = self.row_status(agent, facts);
        let check = self
            .check_status_button(agent, facts, cx)
            .unwrap_or_else(|| div().into_any_element());
        let head = h_flex()
            .px_4()
            .pb_2()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(crate::workspace::provider_mark(
                &agent.provider,
                18.,
                look.muted,
            ))
            .child(div().text_base().font_semibold().child(display_name(agent)))
            .when_some(self.version(&agent.id), |head, version| {
                head.child(
                    div()
                        .text_xs()
                        .font_family(look.mono.clone())
                        .text_color(look.muted)
                        .child(version),
                )
            });
        let extras = [
            self.antigravity_notice(agent, facts, look),
            self.codex_help(agent, facts, look),
        ];
        let removed = self.page.removed.contains(&agent.id).then(|| {
            let id = agent.id.clone();
            h_flex()
                .px_4()
                .py_3()
                .gap_3()
                .flex_wrap()
                .items_center()
                .justify_between()
                .border_t_1()
                .border_color(look.border)
                .child(div().text_sm().child(REMOVED_REASON))
                .child(
                    Button::new("discard-removed")
                        .outline()
                        .small()
                        .label("Discard")
                        .on_click(cx.listener(move |this, _, _, cx| this.discard_removed(&id, cx))),
                )
        });
        v_flex()
            .child(head)
            .children(removed)
            .child(
                v_flex()
                    .border_t_1()
                    .border_color(look.border)
                    .child(setting_row(look, "Status", Some(status.into()), check))
                    .children(self.release_controls(&agent.id, look, cx))
                    .children(
                        extras
                            .into_iter()
                            .flatten()
                            .map(|extra| div().px_4().pb_3().child(extra)),
                    ),
            )
            .into_any_element()
    }

    fn accounts_section(
        &self,
        agent: &AgentChoice,
        facts: &AgentFacts,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut rows = Vec::new();
        let buttons = self.terminal_login_buttons(agent, facts, cx);
        if !facts.managed && (!buttons.is_empty() || facts.is_signing_out) {
            let status = if facts.is_signing_out {
                "Signing out…".to_owned()
            } else if facts.is_probing {
                "Checking account…".to_owned()
            } else {
                facts.status.as_ref().map(status_label).unwrap_or_default()
            };
            rows.push(setting_row(
                look,
                "Terminal account",
                Some(status.into()),
                h_flex().gap_2().flex_wrap().children(buttons),
            ));
        }
        if let Some(add) = self.add_account_button(agent, facts) {
            let id = agent.id.clone();
            let add = add.on_click(
                cx.listener(move |this, _, window, cx| this.add_account(&id, window, cx)),
            );
            rows.push(h_flex().px_4().py_2().child(add).into_any_element());
        }
        let accounts = self.account_rows(agent, facts, look, cx);
        if accounts.is_empty() && rows.is_empty() && facts.multi_account {
            rows.push(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(look.muted)
                    .child("No Tempa accounts")
                    .into_any_element(),
            );
        }
        rows.extend(accounts);
        (!rows.is_empty()).then(|| flat_section(look, Group::Accounts, rows))
    }

    fn setup_section(
        &self,
        agent: &AgentChoice,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut rows = Vec::new();
        let signing_in = self
            .auth_terminal_target
            .as_ref()
            .is_some_and(|t| t.provider == agent.id);
        if signing_in {
            let scroll = if self.page.narrow.get() {
                &self.scroll
            } else {
                &self.page.detail_scroll
            };
            if let Some(card) = self.sign_in_card(scroll, look, cx) {
                rows.push(div().px_4().py_3().child(card).into_any_element());
            }
        }
        let field = |input, label: &'static str| {
            div().w(px(240.)).child(
                Input::new(input)
                    .aria_label(label)
                    .px_3()
                    .h(theme::layout::input_h()),
            )
        };
        if self.is_builtin(agent) {
            rows.push(setting_row(
                look,
                "Binary path",
                Some("Path to the agent's program. Leave empty to use the one on PATH.".into()),
                field(&self.instance.override_path, "Binary path"),
            ));
            rows.push(setting_row(
                look,
                "Launch arguments",
                Some("Extra arguments the agent starts with.".into()),
                field(&self.instance.override_args, "Launch arguments"),
            ));
            rows.push(
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_2()
                    .child(
                        Button::new("override-save")
                            .primary()
                            .small()
                            .label("Save override")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_override(false, window, cx)
                            })),
                    )
                    .child(
                        Button::new("override-reset")
                            .outline()
                            .small()
                            .label("Reset override")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_override(true, window, cx)
                            })),
                    )
                    .into_any_element(),
            );
        } else if let Some(provider) = self.custom_providers.iter().find(|c| c.id == agent.id) {
            let id = provider.id.clone();
            let command = format!("{} {}", provider.program, provider.args.join(" "));
            let control = if provider.registry.is_none() {
                Button::new(SharedString::from(format!("rm-custom-{id}")))
                    .accessibility_label(format!("Remove {}", provider.label))
                    .outline()
                    .small()
                    .icon(IconName::Trash)
                    .label("Remove")
                    .disabled(self.removing.contains(&id))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.remove_custom_provider(&id, cx)),
                    )
            } else {
                // Its sign-in, update and removal come with the registry.
                Button::new("registry-read")
                    .outline()
                    .small()
                    .label("Read the registry")
                    .disabled(self.registry.loading)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_registry(cx)))
            };
            match self
                .registry_entry(&agent.id)
                .filter(|_| provider.registry.is_some())
            {
                Some(entry) => rows.push(self.render_registry_row(entry, look, cx)),
                None => rows.push(setting_row(look, "Command", Some(command.into()), control)),
            }
        }
        (!rows.is_empty()).then(|| flat_section(look, Group::Overrides, rows))
    }

    fn agent_sections(
        &self,
        agent: &AgentChoice,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let facts = self.agent_facts(agent);
        let mut sections = vec![self.status_block(agent, &facts, look, cx)];
        sections.extend(self.accounts_section(agent, &facts, look, cx));
        sections.extend(self.setup_section(agent, look, cx));
        if agent.offline {
            return sections;
        }
        let environment = self.render_environment(look, cx);
        sections.push(flat_section(look, Group::Environment, vec![environment]));
        let models = div()
            .px_4()
            .py_3()
            .child(self.render_custom_models(look, cx))
            .into_any_element();
        sections.push(flat_section(look, Group::Models, vec![models]));
        let mut runtime = Vec::new();
        if agent.id == "claude-code" {
            runtime.push(self.render_compact_window(look, cx));
        }
        if !self.settings.hidden_skills.is_empty() {
            runtime.push(self.render_hidden_skills(look, cx));
        }
        if !runtime.is_empty() {
            sections.push(flat_section(look, Group::Runtime, runtime));
        }
        sections
    }

    /// What "Add provider" shows: a local command, or an agent from the registry.
    fn add_sections(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let custom = v_flex()
            .px_4()
            .py_3()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(look.muted)
                    .child("Add one if your ACP agent runs from a local executable."),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_end()
                    .gap_2p5()
                    .child(labeled_field(look, "Provider name", &self.new_label))
                    .child(labeled_field(look, "Executable", &self.new_program)),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(look.muted)
                            .child("Arguments, one per line (optional)"),
                    )
                    .child(Textarea::new(&self.new_args).aria_label("Arguments, one per line")),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_end()
                    .gap_2p5()
                    .child(labeled_field(
                        look,
                        "Default model (optional)",
                        &self.new_model,
                    ))
                    .child(
                        Button::new("add-custom-provider")
                            .primary()
                            .small()
                            .label("Add")
                            .disabled(self.adding_provider.is_some())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_custom_provider(window, cx)
                            })),
                    ),
            )
            .into_any_element();
        let registry = div()
            .px_4()
            .py_3()
            .child(self.render_registry_section(look, cx))
            .into_any_element();
        vec![
            flat_section(look, Group::Custom, vec![custom]),
            flat_section(look, Group::Registry, vec![registry]),
        ]
    }

    /// The card with the list and the detail of the picked row.
    fn render_provider_card(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let shown = self.shown_id();
        // Side by side, a search result in the detail scrolls that pane.
        let mut detail_look = self.look(cx);
        if !self.page.narrow.get()
            && let Some(target) = &mut detail_look.target
        {
            target.scroll = self.page.detail_scroll.clone();
        }
        let sections = match self.agents.iter().find(|a| a.id == shown) {
            Some(agent) => self.agent_sections(agent, &detail_look, cx),
            None => self.add_sections(&detail_look, cx),
        };
        let detail = v_flex().gap_6().py_4().children(sections);
        let list = self.render_provider_list(&shown, look, cx);
        let narrow = self.page.narrow.clone();
        let reached = look.target.as_ref().map(|t| t.reached.clone());
        let card = div()
            .w_full()
            .rounded(look.radius)
            .border_1()
            .border_color(look.border)
            .bg(look.surface)
            .overflow_hidden()
            .on_prepaint(move |bounds, window, _| {
                let now = bounds.size.width < px(WIDE_FROM);
                if narrow.replace(now) != now {
                    // The other layout scrolls something else.
                    if let Some(reached) = &reached {
                        reached.set(false);
                    }
                    window.on_next_frame(|window, _| window.refresh());
                }
            });
        if self.page.narrow.get() {
            return card
                .child(list)
                .child(div().border_t_1().border_color(look.border).child(detail))
                .into_any_element();
        }
        // As T3: the window less its chrome, from 32rem to 44rem.
        let height = (self.page.viewport_h - 176.).clamp(512., 704.);
        card.child(
            h_flex()
                .h(px(height))
                .items_start()
                .child(
                    div()
                        .flex_none()
                        .w(px(LIST_W))
                        .h_full()
                        .border_r_1()
                        .border_color(look.border)
                        .child(list),
                )
                .child(
                    div()
                        .id("provider-detail")
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.page.detail_scroll)
                        .child(detail),
                ),
        )
        .into_any_element()
    }

    pub(in crate::settings_view) fn render_providers_tab(
        &self,
        cx: &mut Context<Self>,
    ) -> Sections {
        let look = self.look(cx);
        let add_account = Button::new("guided-add-account")
            .small()
            .ghost()
            .icon(IconName::Plus)
            .label("Add account")
            .disabled(self.auth_running(cx))
            .on_click(cx.listener(|this, _, window, cx| this.choose_supported_account(window, cx)));
        // An agent with its own "Add account" button shows only that one.
        let shown = self.shown_id();
        let own_add = self
            .agents
            .iter()
            .any(|a| a.id == shown && self.add_account_button(a, &self.agent_facts(a)).is_some());
        let actions = h_flex()
            .gap_1()
            .children((!own_add).then_some(add_account))
            .child(self.auto_release_control(cx))
            .child(self.refresh_providers_button(cx))
            .into_any_element();

        let installed = self
            .agents
            .iter()
            .any(|a| !a.offline && !self.agent_facts(a).unavailable);
        let none_installed = (!installed).then(|| {
            v_flex()
                .gap_2()
                .p_4()
                .rounded(look.radius)
                .border_1()
                .border_color(look.border)
                .bg(look.surface)
                .child(div().text_sm().font_medium().child("No installed agents detected"))
                .child(div().text_xs().text_color(look.muted).child(
                    "Browse available agents, or install a provider’s CLI and choose Refresh to detect it.",
                ))
                .child(
                    h_flex().child(
                        Button::new("browse-registry-empty")
                            .outline()
                            .small()
                            .label("Browse the ACP Registry")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_group(Group::Registry, window, cx)
                            })),
                    ),
                )
        });
        // A sign-in the detail pane does not show: a shell, a registry agent,
        // or a provider that is not the picked one.
        let in_detail = self
            .auth_terminal_target
            .as_ref()
            .is_some_and(|t| t.provider == shown);
        let sign_in = (!in_detail)
            .then(|| self.sign_in_card(&self.scroll, &look, cx))
            .flatten();
        let body = v_flex()
            .gap_3()
            .children(none_installed)
            .children(sign_in)
            .child(self.render_provider_card(&look, cx))
            .into_any_element();

        let shortcuts = disclosure(
            "toggle-quick-auth",
            Group::Login.title(),
            None,
            self.show_quick_auth,
            |this, _| this.show_quick_auth = !this.show_quick_auth,
            |cx| {
                h_flex()
                    .gap_2()
                    .items_center()
                    .children(QUICK_AUTH.iter().map(|&(label, command)| {
                        Button::new(SharedString::from(format!("quick-{label}")))
                            .outline()
                            .small()
                            .icon(IconName::SquareTerminal)
                            .label(label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_shell_terminal(command.to_owned(), window, cx)
                            }))
                    }))
                    .into_any_element()
            },
            &look,
            cx,
        );

        vec![
            (
                Group::Providers,
                section_with_action(&look, Group::Providers.title(), Some(actions), body),
            ),
            (Group::UsageAccess, self.render_usage_access(cx)),
            self.section(
                &look,
                Group::Generators,
                self.text_generator_rows(&look, cx),
            ),
            (Group::Login, shortcuts),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::provider_instance::VarRows;
    use super::super::super::{ROWS, SettingsTab};
    use super::*;
    use gpui_kit::{
        AnyWindowHandle, Entity, TestAppContext, base::Root, size, test::TestWindowExt as _,
    };
    use tempa_engine::{Engine, EnvVar, ProviderOverride};

    /// The page with a signed-in Codex, an OpenCode that is not installed and
    /// Claude Code with one account.
    fn page(
        width: f32,
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, Entity<SettingsView>, AnyWindowHandle) {
        page_sized(width, 850., cx)
    }

    fn page_sized(
        width: f32,
        height: f32,
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, Entity<SettingsView>, AnyWindowHandle) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        engine.add_provider_account("claude-code", "Work").unwrap();
        engine
            .upsert_custom_provider(CustomProviderConfig {
                id: "mine".into(),
                label: "Mine".into(),
                program: "mine".into(),
                args: vec!["acp".into()],
                env: Vec::new(),
                default_model: "default".into(),
                enabled: true,
                registry: None,
            })
            .unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let frame = cx.open_window(size(px(width), px(height)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                this.tab = SettingsTab::Providers;
                this.refresh_agents();
                this.agents.retain(|a| {
                    ["opencode", "codex", "claude-code", "mine"].contains(&a.id.as_str())
                });
                this.agents.sort_by_key(|a| a.id != "opencode");
                for agent in &mut this.agents {
                    agent.available = agent.id != "opencode";
                }
                this.auth.insert(
                    "codex".into(),
                    AuthProbe {
                        cli: Some(PathBuf::from("/mock/codex")),
                        status: AuthStatus::SignedIn {
                            detail: Some("me@x.dev".into()),
                        },
                    },
                );
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        cx.run_until_parked();
        (data, view.unwrap(), frame.into())
    }

    fn frame(
        window: AnyWindowHandle,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Window, &mut App),
    ) {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            act(window, app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn the_list_shows_installed_first_and_says_how_each_stands(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        frame(window, cx, |w, app| {
            view.update(app, |this, _| {
                let order: Vec<&str> = this.listed().iter().map(|a| a.id.as_str()).collect();
                assert_eq!(order.last(), Some(&"opencode"));
                let status = |id: &str| {
                    let agent = this.agents.iter().find(|a| a.id == id).unwrap();
                    this.row_status(agent, &this.agent_facts(agent))
                };
                assert_eq!(
                    status("codex"),
                    (Tone::Ready, "Signed in as me@x.dev".into())
                );
                assert_eq!(status("opencode"), (Tone::Neutral, "Not installed".into()));
                assert_eq!(status("claude-code").1, "Signed out");
            });
            assert!(w.find("provider-row-opencode").visible());
            assert!(w.find(ADD).visible());
        });
    }

    #[gpui_kit::test]
    fn the_rows_switch_disables_the_provider_and_brings_it_back(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        let status = |cx: &mut TestAppContext| {
            cx.update(|app| {
                let this = view.read(app);
                let agent = this.agents.iter().find(|a| a.id == "codex").unwrap();
                this.row_status(agent, &this.agent_facts(agent)).1
            })
        };
        frame(window, cx, |w, app| w.click("provider-enable-codex", app));
        assert_eq!(status(cx), "Disabled");
        cx.update(|app| assert!(view.read(app).engine.settings().unwrap().is_off("codex")));
        frame(window, cx, |w, app| w.click("provider-enable-codex", app));
        cx.update(|app| assert!(!view.read(app).engine.settings().unwrap().is_off("codex")));
    }

    #[gpui_kit::test]
    fn arrows_move_through_the_rows_and_enter_picks(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        let order = cx.update(|app| view.read(app).row_ids());
        frame(window, cx, |w, app| {
            w.click(
                SharedString::from(format!("provider-row-{}", order[0])),
                app,
            );
        });
        frame(window, cx, |w, app| w.press("down", app));
        frame(window, cx, |w, app| {
            assert_eq!(view.read(app).shown_id(), order[0], "Down only moves");
            w.press("enter", app);
        });
        frame(window, cx, |_, app| {
            assert_eq!(view.read(app).shown_id(), order[1]);
        });
    }

    #[gpui_kit::test]
    fn the_add_row_offers_a_local_command_and_the_registry(cx: &mut TestAppContext) {
        let (_data, view, window) = page(900., cx);
        // A narrow page puts the detail under the list.
        frame(window, cx, |_, _| {});
        frame(window, cx, |w, app| {
            assert!(view.read(app).page.narrow.get());
            w.click(ADD, app);
        });
        frame(window, cx, |w, _| {
            assert!(w.try_find("add-custom-provider").is_some());
            assert!(w.try_find("registry-refresh").is_some());
            assert!(w.try_find("override-save").is_none());
        });
    }

    #[gpui_kit::test]
    fn every_row_of_every_provider_is_found_by_the_search(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        cx.update(|app| {
            view.update(app, |this, _| {
                this.settings.hidden_skills = vec!["review".into()];
            })
        });
        let ids = cx.update(|app| view.read(app).row_ids());
        let mut seen = Vec::new();
        for id in ids {
            cx.update(|app| view.update(app, |this, cx| this.show_provider(&id, cx)));
            frame(window, cx, |w, app| {
                ROWS.take();
                w.render_frame(app);
                seen.extend(ROWS.take());
            });
        }
        for row in [
            "Status",
            "Terminal account",
            "Binary path",
            "Launch arguments",
            "Command",
            "Auto-compact window",
            "Hidden skills",
        ] {
            assert!(seen.contains(&row), "{row} is not drawn");
        }
        for row in seen {
            assert!(
                Group::search(row)
                    .iter()
                    .any(|f| f.group.tab() == SettingsTab::Providers),
                "the search does not find {row}"
            );
        }
    }

    #[gpui_kit::test]
    fn links_and_search_results_pick_the_provider_they_need(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        frame(window, cx, |w, app| {
            view.update(app, |this, cx| {
                this.show_provider("claude-code@work", cx);
                assert_eq!(this.shown_id(), "claude-code");
                this.show_provider("codex", cx);
                let found = *Group::search("auto-compact window").first().unwrap();
                this.open_found(found, w, cx);
                assert_eq!(this.shown_id(), "claude-code");
            });
        });
        settle(window, cx);
        frame(window, cx, |w, app| {
            assert!(w.find("compact-window-save").visible());
            view.update(app, |this, cx| {
                this.open_group(Group::Registry, w, cx);
                assert_eq!(this.shown_id(), ADD);
            });
        });
    }

    /// Frames for a page that scrolls to something after it is laid out.
    fn settle(window: AnyWindowHandle, cx: &mut TestAppContext) {
        for _ in 0..4 {
            frame(window, cx, |_, _| {});
        }
    }

    fn show(
        view: &Entity<SettingsView>,
        id: &str,
        window: AnyWindowHandle,
        cx: &mut TestAppContext,
    ) {
        cx.update(|app| view.update(app, |this, cx| this.show_provider(id, cx)));
        frame(window, cx, |_, _| {});
    }

    fn type_args(
        view: &Entity<SettingsView>,
        text: &str,
        window: AnyWindowHandle,
        cx: &mut TestAppContext,
    ) {
        let text = text.to_owned();
        frame(window, cx, |w, app| {
            view.update(app, |this, cx| {
                this.instance
                    .override_args
                    .update(cx, |s, cx| s.set_value(text, w, cx));
            });
        });
    }

    fn typed_args(view: &Entity<SettingsView>, cx: &mut TestAppContext) -> String {
        cx.update(|app| read_text(&view.read(app).instance.override_args, app))
    }

    #[gpui_kit::test]
    fn a_search_result_reaches_its_section_on_a_narrow_page(cx: &mut TestAppContext) {
        let (_data, view, window) = page_sized(900., 600., cx);
        settle(window, cx);
        frame(window, cx, |w, app| {
            view.update(app, |this, cx| {
                let found = *Group::search("auto-compact window").first().unwrap();
                this.open_found(found, w, cx);
            });
        });
        settle(window, cx);
        frame(window, cx, |w, _| {
            assert!(w.find("compact-window-save").visible());
        });
    }

    #[gpui_kit::test]
    fn the_shown_provider_stays_when_the_order_changes(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        frame(window, cx, |_, _| {});
        let first = cx.update(|app| view.read(app).shown_id());
        assert_ne!(first, "opencode");
        type_args(&view, "--typed", window, cx);
        // A late probe finds OpenCode, which then leads the list.
        cx.update(|app| {
            view.update(app, |this, cx| {
                for agent in &mut this.agents {
                    agent.available = true;
                }
                cx.notify();
            })
        });
        frame(window, cx, |_, app| {
            assert_eq!(view.read(app).row_ids()[0], "opencode");
            assert_eq!(view.read(app).shown_id(), first);
        });
        assert_eq!(typed_args(&view, cx), "--typed");
    }

    #[gpui_kit::test]
    fn a_provider_removed_elsewhere_keeps_its_page_while_text_waits(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        show(&view, "mine", window, cx);
        frame(window, cx, |w, app| {
            view.update(app, |this, cx| {
                let vars = [EnvVar {
                    name: "TYPED".into(),
                    value: "1".into(),
                    ..EnvVar::default()
                }];
                this.instance.env = VarRows::new(&vars, false, w, cx);
                this.engine.remove_custom_provider("mine").unwrap();
                this.custom_providers = this.engine.custom_providers().unwrap();
                this.refresh_agents();
                cx.notify();
            });
        });
        frame(window, cx, |w, app| {
            assert_eq!(view.read(app).shown_id(), "mine");
            assert!(w.find("provider-row-mine").visible());
            view.update(app, |this, cx| {
                this.instance.env = VarRows::default();
                cx.notify();
            });
        });
        settle(window, cx);
        frame(window, cx, |w, app| {
            assert_ne!(view.read(app).shown_id(), "mine");
            assert!(w.try_find("provider-row-mine").is_none());
        });
    }

    #[gpui_kit::test]
    fn a_removed_providers_page_saves_nothing_and_discard_closes_it(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        show(&view, "mine", window, cx);
        frame(window, cx, |w, app| {
            view.update(app, |this, cx| {
                let vars = [EnvVar {
                    name: "TYPED".into(),
                    value: "sk-typed".into(),
                    sensitive: true,
                    ..EnvVar::default()
                }];
                this.instance.env = VarRows::new(&vars, false, w, cx);
                this.instance
                    .model
                    .update(cx, |s, cx| s.set_value("late", w, cx));
                this.engine.remove_custom_provider("mine").unwrap();
                this.resume(None, true, w, cx);
            });
        });
        settle(window, cx);
        frame(window, cx, |w, app| {
            w.click("instance-env-save", app);
            w.click("custom-model-add", app);
        });
        settle(window, cx);
        cx.update(|app| {
            let this = view.read(app);
            let saved = this.engine.settings().unwrap();
            assert!(!saved.provider_env.contains_key("mine"));
            assert!(!saved.custom_models.contains_key("mine"));
            assert_eq!(this.notice, None, "the buttons are off, not failing");
        });
        frame(window, cx, |w, app| w.click("discard-removed", app));
        settle(window, cx);
        frame(window, cx, |w, app| {
            assert_ne!(view.read(app).shown_id(), "mine");
            assert!(w.try_find("provider-row-mine").is_none());
            assert!(!view.read(app).unfinished(app), "the text is forgotten");
        });
    }

    #[gpui_kit::test]
    fn unsaved_text_waits_for_its_provider(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        show(&view, "codex", window, cx);
        type_args(&view, "--typed", window, cx);
        show(&view, "claude-code", window, cx);
        assert_eq!(typed_args(&view, cx), "");
        frame(window, cx, |w, app| {
            assert!(view.read(app).unfinished(app), "closing keeps the view");
            let row = w.find("provider-row-codex");
            assert!(row.label().unwrap().ends_with("unsaved changes"));
        });
        // The "Add provider" page puts them aside too.
        show(&view, ADD, window, cx);
        show(&view, "codex", window, cx);
        assert_eq!(typed_args(&view, cx), "--typed");
        frame(window, cx, |w, _| {
            let row = w.find("provider-row-codex");
            assert!(!row.label().unwrap().ends_with("unsaved changes"));
        });
    }

    #[gpui_kit::test]
    fn a_result_picks_a_provider_that_has_its_section(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        show(&view, "codex", window, cx);
        frame(window, cx, |w, app| {
            view.update(app, |this, cx| {
                this.open_group(Group::Runtime, w, cx);
                assert_eq!(this.shown_id(), "claude-code");
                this.show_provider(ADD, cx);
                let status = Found {
                    group: Group::Providers,
                    title: "Status",
                };
                this.open_found(status, w, cx);
                assert_ne!(this.shown_id(), ADD);
            });
        });
    }

    #[gpui_kit::test]
    fn arrows_keep_the_row_on_screen_on_a_narrow_page(cx: &mut TestAppContext) {
        let (_data, view, window) = page_sized(900., 360., cx);
        settle(window, cx);
        let order = cx.update(|app| view.read(app).row_ids());
        frame(window, cx, |w, app| {
            w.click(
                SharedString::from(format!("provider-row-{}", order[0])),
                app,
            );
        });
        for _ in 1..order.len() {
            frame(window, cx, |w, app| w.press("down", app));
        }
        settle(window, cx);
        frame(window, cx, |w, _| assert!(w.find(ADD).visible()));
    }

    #[gpui_kit::test]
    fn a_removed_provider_leaves_no_form_behind(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        let config = cx.update(|app| {
            view.update(app, |this, _| {
                let var = EnvVar {
                    name: "OLD".into(),
                    value: "1".into(),
                    ..EnvVar::default()
                };
                this.settings = this.engine.set_provider_env("mine", vec![var]).unwrap();
                this.saved_settings = this.settings.clone();
                this.custom_providers[0].clone()
            })
        });
        show(&view, "mine", window, cx);
        frame(window, cx, |w, app| {
            view.update(app, |this, cx| {
                let vars = [EnvVar {
                    name: "TYPED".into(),
                    value: "1".into(),
                    ..EnvVar::default()
                }];
                this.instance.env = VarRows::new(&vars, false, w, cx);
            });
        });
        show(&view, ADD, window, cx);
        cx.update(|app| view.update(app, |this, cx| this.remove_custom_provider("mine", cx)));
        cx.run_until_parked();
        cx.update(|app| {
            assert!(!view.read(app).unfinished(app), "its draft went with it");
            view.update(app, |this, _| {
                this.engine.upsert_custom_provider(config).unwrap();
                this.custom_providers = this.engine.custom_providers().unwrap();
                this.refresh_agents();
            })
        });
        show(&view, "mine", window, cx);
        cx.update(|app| assert!(view.read(app).instance.env.read(app).is_empty()));
    }

    #[gpui_kit::test]
    fn only_an_edited_form_counts_as_unfinished(cx: &mut TestAppContext) {
        let (_data, view, window) = page(1280., cx);
        frame(window, cx, |w, app| {
            view.update(app, |this, cx| {
                assert!(!this.unfinished(cx));
                let provider_id = this.instance.override_provider.clone().unwrap();
                this.settings.provider_overrides.push(ProviderOverride {
                    provider_id,
                    binary_path: None,
                    extra_args: vec!["-a".into(), "-b".into()],
                });
                this.rebase_forms(w, cx);
                this.instance
                    .override_args
                    .update(cx, |s, cx| s.set_value("-a   -b", w, cx));
                assert!(!this.unfinished(cx), "spacing is not an edit");
                this.instance
                    .override_path
                    .update(cx, |s, cx| s.set_value("/opt/codex", w, cx));
                assert!(this.unfinished(cx));
            });
        });
    }
}
