//! The list above the composer that completes a `/` command, a `$` skill or an
//! `@` file: the word at the caret decides what it offers, arrow keys and the pointer
//! move through it, Enter or Tab picks, Escape puts it away.

use std::ops::Range;

use super::drag::DraggedThread;
use super::pull_mentions;
use super::*;
use gpui_kit::{
    Bounds, MouseMoveEvent, Role,
    base::TestSupportExt as _,
    component::{
        ElementExt as _,
        input::{Enter, Escape, IndentInline, MoveDown, MoveUp},
    },
    relative, rems,
};

/// How far the list goes in from the composer's sides.
const INSET: f32 = 22.;
/// How far it reaches behind the composer, so the two read as one piece.
const OVERLAP: f32 = 17.;
const MAX_H: f32 = 288.;
/// Most files and folders offered at once.
const PATH_ROWS: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TriggerKind {
    Slash,
    Skill,
    /// `:`, a skill's instructions written into the message.
    SkillText,
    Path,
    /// `#`, the repository's pull requests.
    Pull,
}

/// The word at the caret that asks for suggestions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Trigger {
    pub(super) kind: TriggerKind,
    /// What follows the `/`, `$` or `@`, up to the caret.
    pub(super) query: String,
    /// The word up to the caret, in bytes.
    pub(super) range: Range<usize>,
}

/// The trigger in `text` with the caret at byte `caret`.
pub(super) fn trigger_at(text: &str, caret: usize) -> Option<Trigger> {
    let before = text.get(..caret)?;
    let start = before
        .char_indices()
        .rfind(|(_, c)| c.is_whitespace())
        .map_or(0, |(at, c)| at + c.len_utf8());
    if let Some(query) = before[start..].strip_prefix('/') {
        // A second slash anywhere in the word makes it a path.
        let word = text[start + 1..].split(char::is_whitespace).next()?;
        return (!word.contains(['/', '\\'])).then(|| Trigger {
            kind: TriggerKind::Slash,
            query: query.to_owned(),
            range: start..caret,
        });
    }
    if let Some(query) = before[start..].strip_prefix('$') {
        // `$5` is an amount of money.
        let amount = query.starts_with(|c: char| c.is_ascii_digit() || c == '.');
        return (!amount).then(|| Trigger {
            kind: TriggerKind::Skill,
            query: query.to_owned(),
            range: start..caret,
        });
    }
    if let Some(query) = before[start..].strip_prefix(':') {
        // `:)` is a face, not a skill.
        let named = query.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '-')
            || query.is_empty();
        return named.then(|| Trigger {
            kind: TriggerKind::SkillText,
            query: query.to_owned(),
            range: start..caret,
        });
    }
    if let Some(hash) = before[start..].rfind('#').map(|at| start + at) {
        let query = &before[hash + 1..];
        // As T3 Code has it: `#`, `(#12`, never a Markdown heading's second `#`.
        let opens = before[start..hash].chars().all(|c| c == '(');
        let word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
        if opens && query.chars().all(word) && !query.starts_with(['_', '-']) {
            return Some(Trigger {
                kind: TriggerKind::Pull,
                query: query.to_owned(),
                range: hash..caret,
            });
        }
    }
    let (at, query) = mentions::mention_query(before)?;
    Some(Trigger {
        kind: TriggerKind::Path,
        query: query.to_owned(),
        range: at..caret,
    })
}

/// How well a command fits what was typed after the `/`, lower is better: its
/// name first, then its description, then the letters in order.
fn score(name: &str, description: &str, query: &str) -> Option<usize> {
    let place = |text: &str, base: usize| {
        let at = text.find(query)?;
        let word_start = !text[..at]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        let tier = match (at, word_start) {
            (0, _) if text.len() == query.len() => 0,
            (0, _) => 1,
            (_, true) => 2,
            (_, false) => 3,
        };
        Some(base + tier)
    };
    let (name, description) = (name.to_lowercase(), description.to_lowercase());
    place(&name, 0)
        .or_else(|| place(&description, 10))
        .or_else(|| mentions::is_subsequence(query, &name).then_some(20))
}

/// A skill's row in the `/` list reads `/skill:name`, so that can be typed too.
fn slash_skill_score(name: &str, description: &str, query: &str) -> Option<usize> {
    let wanted = query.strip_prefix("skill:").unwrap_or(query);
    if wanted == "skill" {
        return Some(0);
    }
    score(name, description, wanted).or_else(|| "skill".starts_with(query).then_some(usize::MAX))
}

/// The rows that fit, best first, each name once. Without a query they keep
/// their order.
fn ranked(
    rows: impl Iterator<Item = Suggestion>,
    query: &str,
    score: impl Fn(&Suggestion) -> Option<usize>,
) -> Vec<Suggestion> {
    let mut rows: Vec<(usize, Suggestion)> =
        rows.filter_map(|row| Some((score(&row)?, row))).collect();
    if !query.is_empty() {
        rows.sort_by_key(|(score, _)| *score);
    }
    let mut named = std::collections::HashSet::new();
    rows.into_iter()
        .map(|(_, row)| row)
        .filter(|row| named.insert(row.id()))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Pick {
    Command(SlashCommand),
    /// A saved workflow's slash name and its prompt.
    Workflow(String, String),
    /// A slash command of the agent.
    Agent(String),
    Skill(agent_commands::OfferedSkill),
    Path(String),
    Chat(ThreadId),
    /// The words that name a model.
    Model(String),
    /// A project's folder.
    Project(String),
    Pull(pull_mentions::PullPick),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Suggestion {
    pub(super) label: String,
    pub(super) description: String,
    pub(super) pick: Pick,
}

impl Suggestion {
    /// Whether the letters of `query` are in the name, in order.
    fn named(&self, query: &str) -> bool {
        let query = query.to_lowercase();
        let query = query.strip_prefix("skill:").unwrap_or(&query);
        mentions::is_subsequence(query, &self.label.to_lowercase())
            || matches!(self.pick, Pick::Skill(_)) && "skill".starts_with(query)
    }

    fn starts_with(&self, query: &str) -> bool {
        self.label
            .trim_start_matches('/')
            .to_lowercase()
            .starts_with(&query.to_lowercase())
    }

    fn id(&self) -> SharedString {
        match &self.pick {
            Pick::Command(command) => format!("slash-{}", command.name()),
            Pick::Workflow(slash, _) => format!("workflow-{slash}"),
            Pick::Agent(slash) => format!("agent-command-{slash}"),
            Pick::Skill(skill) => format!("skill-{}", skill.name),
            Pick::Path(path) => format!("mention-{path}"),
            Pick::Chat(id) => format!("chat-{id}"),
            Pick::Model(written) => written.clone(),
            Pick::Project(path) => format!("project-{path}"),
            Pick::Pull(pull) => format!("pull-{}", pull.number),
        }
        .into()
    }
}

#[derive(Default)]
pub(super) struct SuggestionMenu {
    /// The highlighted row and the word it was highlighted for. Typing goes
    /// back to the first row.
    active: Option<(Trigger, SharedString)>,
    /// Where the word starts whose list was put away.
    pub(super) dismissed: Option<usize>,
    scroll: ScrollHandle,
    /// Where the composer is on screen.
    composer: Rc<std::cell::Cell<Bounds<Pixels>>>,
}

impl SuggestionMenu {
    /// Another message is in the composer.
    pub(super) fn reset(&mut self) {
        self.active = None;
        self.dismissed = None;
    }
}

impl Workspace {
    /// Whether the word is the first of the message.
    fn starts_message(&self, trigger: &Trigger, cx: &App) -> bool {
        self.composer.read(cx).value()[..trigger.range.start]
            .trim()
            .is_empty()
    }

    /// The word at the caret, unless its list was put away or turned off.
    pub(super) fn suggestion_trigger(&self, cx: &App) -> Option<Trigger> {
        let composer = self.composer.read(cx);
        let trigger = trigger_at(composer.value().as_ref(), composer.cursor())?;
        let hidden = trigger.kind == TriggerKind::Slash && !self.settings.show_slash_menu;
        (!hidden && self.suggestion_menu.dismissed != Some(trigger.range.start)).then_some(trigger)
    }

    fn suggestions(&self, trigger: &Trigger, cx: &App) -> Vec<Suggestion> {
        let query = trigger.query.to_lowercase();
        let at_start = self.starts_message(trigger, cx);
        if trigger.kind == TriggerKind::Path {
            let files = self.path_matches(&query).into_iter().map(|path| {
                let (parent, name) = path
                    .trim_end_matches('/')
                    .rsplit_once('/')
                    .unwrap_or(("", path.trim_end_matches('/')));
                Suggestion {
                    label: name.to_owned(),
                    description: parent.to_owned(),
                    pick: Pick::Path(path.clone()),
                }
            });
            return self.named_rows(&query).into_iter().chain(files).collect();
        }
        if trigger.kind == TriggerKind::Pull {
            return self.pull_rows(&trigger.query);
        }
        let (agent, mut skills) = self.offered_by_agent();
        // Writing out a skill's text works for any agent, anywhere in the message,
        // and only for a skill that is a file here.
        if trigger.kind == TriggerKind::SkillText {
            skills.retain(|skill| skill.file.is_some());
        } else if !at_start && !self.takes_skills_anywhere() {
            skills.clear();
        }
        let skills = skills.into_iter().map(|skill| Suggestion {
            label: skill.name.clone(),
            description: skill.description.clone(),
            pick: Pick::Skill(skill),
        });
        if matches!(trigger.kind, TriggerKind::Skill | TriggerKind::SkillText) {
            return ranked(skills, &query, |row| {
                score(&row.label, &row.description, &query)
            });
        }
        let workflows: Vec<Suggestion> = self
            .settings
            .workflows
            .iter()
            .filter_map(|workflow| {
                let slash = workflow.slash()?;
                Some(Suggestion {
                    label: slash.clone(),
                    description: format!("Workflow: {}", workflow.name),
                    pick: Pick::Workflow(slash, workflow.expand("")),
                })
            })
            .collect();
        // A workflow with a built-in's name replaces it, as on Enter.
        let commands = SlashCommand::ALL
            .into_iter()
            .filter(|command| !workflows.iter().any(|w| w.label == command.name()))
            .map(|command| Suggestion {
                label: command.name().to_owned(),
                description: command.description().to_owned(),
                pick: Pick::Command(command),
            })
            // T3's other name for the side chat; the list keeps one of the two.
            .chain(std::iter::once(Suggestion {
                label: "/side".to_owned(),
                description: SlashCommand::Btw.description().to_owned(),
                pick: Pick::Command(SlashCommand::Btw),
            }));
        let agent = agent
            .into_iter()
            .map(|command| (format!("/{}", command.name), command.description))
            .filter(|(slash, _)| {
                slash_exact(slash).is_none() && !workflows.iter().any(|w| w.label == *slash)
            })
            .map(|(slash, description)| Suggestion {
                label: slash.clone(),
                description,
                pick: Pick::Agent(slash),
            });
        // Only skills and the model picker work in the middle of a message.
        let rows = commands
            .chain(workflows.iter().cloned())
            .chain(agent)
            .filter(|row| at_start || row.pick == Pick::Command(SlashCommand::Model))
            .chain(skills.filter(|_| self.settings.show_skills_in_slash_menu));
        ranked(rows, &query, |row| match &row.pick {
            Pick::Skill(skill) => slash_skill_score(&skill.name, &skill.description, &query),
            _ => score(&row.label[1..], &row.description, &query),
        })
    }

    /// The files and folders matching `query`, folders with a `/` at the end.
    fn path_matches(&self, query: &str) -> Vec<String> {
        match (&self.open, &self.mention_files) {
            (Some(open), Some((dir, files))) if *dir == open.workdir => {
                mentions::rank_paths(files, query, PATH_ROWS)
            }
            _ => Vec::new(),
        }
    }

    /// The row the user went to with the arrows or the pointer.
    fn chosen_suggestion(&self, trigger: &Trigger, rows: &[Suggestion]) -> Option<usize> {
        // By name: a skill's details can change while its folders are read.
        let (at, id) = self.suggestion_menu.active.as_ref()?;
        (at == trigger).then(|| rows.iter().position(|row| row.id() == *id))?
    }

    /// The row Enter picks: the chosen one, or the first when it fits by name.
    /// `/status` before the agent listed its commands is a message for the
    /// agent, not the command whose description mentions a status. Later in a
    /// message `/model` only opens the picker, so there it has to be begun.
    fn active_suggestion(&self, trigger: &Trigger, rows: &[Suggestion], cx: &App) -> Option<usize> {
        self.chosen_suggestion(trigger, rows).or_else(|| {
            let first = rows.first()?;
            let fits = match (trigger.kind, &first.pick) {
                (TriggerKind::Slash, Pick::Command(SlashCommand::Model))
                    if !self.starts_message(trigger, cx) =>
                {
                    first.starts_with(&trigger.query)
                }
                (TriggerKind::Slash, _) => first.named(&trigger.query),
                _ => true,
            };
            fits.then_some(0)
        })
    }

    /// Reads the files or skills an open list needs and does not have yet: the
    /// text can also come from a draft, and the agent can change under it.
    fn feed_suggestions(&self, cx: &mut Context<Self>) {
        let Some(trigger) = self.suggestion_trigger(cx) else {
            return;
        };
        let missing = match (&self.open, trigger.kind) {
            (None, _) => false,
            (Some(open), TriggerKind::Path) => {
                self.mention_loading.as_ref() != Some(&open.workdir)
                    && self
                        .mention_files
                        .as_ref()
                        .is_none_or(|(dir, _)| *dir != open.workdir)
            }
            (Some(_), TriggerKind::Pull) => !self.pulls_are_for_open(),
            (Some(_), _) => !self.skills_are_current(),
        };
        if !missing {
            return;
        }
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = view.update(cx, |this, cx| match trigger.kind {
                TriggerKind::Path => this.load_mention_files(false, cx),
                TriggerKind::Pull => this.load_pulls(cx),
                _ => this.load_skills(cx),
            });
        });
    }

    /// Follows the text: a new word reads the files or skills again, and a
    /// list that was put away comes back with the next word.
    pub(super) fn composer_word_changed(&mut self, cx: &mut Context<Self>) {
        let composer = self.composer.read(cx);
        let trigger = trigger_at(composer.value().as_ref(), composer.cursor());
        if trigger.as_ref().map(|t| t.range.start) != self.suggestion_menu.dismissed {
            self.suggestion_menu.dismissed = None;
        }
        match trigger {
            Some(trigger) if trigger.kind == TriggerKind::Path => {
                self.load_mention_files(trigger.query.is_empty(), cx);
            }
            Some(trigger) if trigger.kind == TriggerKind::Pull => {
                self.load_pulls(cx);
                self.look_up_pulls(cx);
            }
            Some(_) => self.load_skills(cx),
            None => self.forget_skills(),
        }
        self.suggestion_menu.active = None;
        self.suggestion_menu.scroll.scroll_to_item(0);
    }

    fn move_suggestion(&mut self, back: bool, cx: &mut Context<Self>) -> bool {
        let Some(trigger) = self.suggestion_trigger(cx) else {
            return false;
        };
        let rows = self.suggestions(&trigger, cx);
        if rows.is_empty() {
            return false;
        }
        let last = rows.len() - 1;
        let next = match (self.active_suggestion(&trigger, &rows, cx), back) {
            (Some(active), false) if active < last => active + 1,
            (Some(active), true) if active > 0 => active - 1,
            (_, false) => 0,
            (_, true) => last,
        };
        self.suggestion_menu.active = Some((trigger, rows[next].id()));
        self.suggestion_menu.scroll.scroll_to_item(next);
        cx.notify();
        true
    }

    /// Picks the highlighted row. False when there is none.
    fn pick_active_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(trigger) = self.suggestion_trigger(cx) else {
            return false;
        };
        let mut rows = self.suggestions(&trigger, cx);
        let Some(active) = self.active_suggestion(&trigger, &rows, cx) else {
            return false;
        };
        let run = self.chosen_suggestion(&trigger, &rows).is_some()
            || rows[active].starts_with(&trigger.query);
        self.pick_suggestion(rows.swap_remove(active).pick, run, window, cx);
        true
    }

    /// `run` carries out a command that needs no text; otherwise it is only
    /// written out, because the user may not have meant that one.
    fn pick_suggestion(
        &mut self,
        pick: Pick,
        run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(trigger) = self.suggestion_trigger(cx) else {
            return;
        };
        // Text around the word stays: the command is only written out, and
        // Enter runs it with that text.
        let alone = run && self.composer.read(cx).value().trim().len() == trigger.range.len();
        let written = match pick {
            Pick::Command(SlashCommand::Model) if run => {
                self.replace_composer_word(trigger.range, "", window, cx);
                return self.open_model_menu(cx);
            }
            Pick::Command(command) if alone && !command.needs_text() => {
                return self.run_slash(command, "", window, cx);
            }
            Pick::Workflow(_, prompt) if alone => {
                return self.run_workflow_here(prompt, window, cx);
            }
            Pick::Command(command) => command.name().to_owned(),
            Pick::Workflow(slash, _) | Pick::Agent(slash) => slash,
            Pick::Skill(skill) if trigger.kind == TriggerKind::SkillText => {
                return self.write_skill(skill, trigger.range, window, cx);
            }
            Pick::Skill(skill) => format!("${}", skill.name),
            Pick::Path(path) | Pick::Project(path) => mention_ref(&path),
            Pick::Model(written) => written,
            Pick::Pull(pull) => {
                if self.reference_pull(pull, cx) {
                    self.replace_composer_word(trigger.range, "", window, cx);
                }
                return;
            }
            Pick::Chat(id) => {
                if self.reference_chat(&id, cx) {
                    self.replace_composer_word(trigger.range, "", window, cx);
                }
                return;
            }
        };
        self.replace_composer_word(trigger.range, &format!("{written} "), window, cx);
    }

    /// Writes the instructions of `skill` over the word at `range`, unless the message
    /// changed or the file could not be read meanwhile.
    fn write_skill(
        &mut self,
        skill: agent_commands::OfferedSkill,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(open), Some(file)) = (&self.open, skill.file) else {
            return;
        };
        let thread = open.thread.id.clone();
        let message = self.composer.read(cx).value();
        cx.spawn_in(window, async move |this, cx| {
            let instructions = cx
                .background_spawn(async move { perihelion_engine::skill_instructions(&file) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let unchanged = this
                    .open
                    .as_ref()
                    .is_some_and(|open| open.thread.id == thread)
                    && this.composer.read(cx).value() == message;
                let Some(instructions) = instructions else {
                    this.notice = Some(format!("Couldn't read the skill {}.", skill.name).into());
                    return cx.notify();
                };
                let whole = format!(
                    "{}{instructions}{}",
                    &message[..range.start],
                    &message[range.end..]
                );
                if unchanged && !this.refuses_long_text(&whole, cx) {
                    this.replace_composer_word(range, &instructions, window, cx);
                }
            });
        })
        .detach();
    }

    /// Replaces `range` of the message and leaves the caret behind it.
    fn replace_composer_word(
        &mut self,
        mut range: Range<usize>,
        with: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // No double space in front of text that is already there.
        if with.ends_with(' ') && self.composer.read(cx).value()[range.end..].starts_with(' ') {
            range.end += 1;
        }
        self.composer.update(cx, |state, cx| {
            state.set_selected_range(range, cx);
            state.replace(with.to_owned(), window, cx);
            state.focus(window, cx);
        });
        self.schedule_composer_draft_save(cx);
        cx.notify();
    }

    /// Whether the `/`, `@` or `$` list is open.
    pub(super) fn suggestions_shown(&self, cx: &App) -> bool {
        self.suggestion_trigger(cx).is_some()
    }

    fn dismiss_suggestions(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(trigger) = self.suggestion_trigger(cx) else {
            return false;
        };
        self.suggestion_menu.dismissed = Some(trigger.range.start);
        cx.notify();
        true
    }

    /// Puts the list above `composer` and gives it the keys it needs.
    pub(super) fn with_suggestions(
        &self,
        composer: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let place = self.suggestion_menu.composer.clone();
        self.feed_suggestions(cx);
        // The model picker's search box is inside the composer too.
        let typing = |this: &Self, window: &Window, cx: &App| {
            let composer = this.composer.read(cx);
            composer.focus_handle(cx).is_focused(window) && !composer.is_composing()
        };
        div()
            .relative()
            .w_full()
            .on_prepaint(move |bounds, _, _| place.set(bounds))
            .on_drop(cx.listener(|this, dragged: &DraggedThread, _, cx| {
                this.reference_dragged(&dragged.id, cx);
            }))
            .capture_action(cx.listener(move |this, _: &MoveUp, window, cx| {
                if typing(this, window, cx)
                    && (this.move_suggestion(true, cx) || this.recall_prompt(true, window, cx))
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(move |this, _: &MoveDown, window, cx| {
                if typing(this, window, cx)
                    && (this.move_suggestion(false, cx) || this.recall_prompt(false, window, cx))
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(move |this, _: &IndentInline, window, cx| {
                if typing(this, window, cx) && this.pick_active_suggestion(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(move |this, enter: &Enter, window, cx| {
                if typing(this, window, cx)
                    && !enter.shift
                    && !enter.secondary
                    && this.pick_active_suggestion(window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(move |this, _: &Escape, window, cx| {
                if typing(this, window, cx) && this.dismiss_suggestions(cx) {
                    cx.stop_propagation();
                }
            }))
            .children(self.render_suggestions(cx))
            .child(composer)
    }

    fn render_suggestions(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let trigger = self.suggestion_trigger(cx)?;
        let rows = self.suggestions(&trigger, cx);
        let muted = cx.theme().muted_foreground;
        let (label, empty): (_, SharedString) = match trigger.kind {
            TriggerKind::Slash => ("Commands", "No matching command.".into()),
            TriggerKind::Skill | TriggerKind::SkillText if self.skills_loading() => {
                ("Skills", "Searching workspace skills...".into())
            }
            TriggerKind::Skill | TriggerKind::SkillText => (
                "Skills",
                "No skills found. Try / to browse provider commands.".into(),
            ),
            TriggerKind::Path if self.mention_loading.is_some() => {
                ("Files and folders", "Searching workspace files...".into())
            }
            TriggerKind::Path => ("Files and folders", "No matching files or folders.".into()),
            TriggerKind::Pull => ("Pull requests", self.no_pulls(&trigger.query)),
        };
        let active = self.active_suggestion(&trigger, &rows, cx);
        let body = if rows.is_empty() {
            div()
                .px_5()
                .pt(px(14.))
                .pb(px(11.))
                .text_xs()
                .text_color(muted)
                .child(empty)
                .into_any_element()
        } else {
            let trigger_kind = trigger.kind;
            let rows = rows.into_iter().enumerate().map(|(ix, row)| {
                let at = (trigger.clone(), row.id());
                let highlight = cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    if Some(ix) != active {
                        this.suggestion_menu.active = Some(at.clone());
                        cx.notify();
                    }
                });
                self.suggestion_row(row, trigger_kind, Some(ix) == active, highlight, cx)
            });
            v_flex()
                .id("suggestion-list")
                .role(Role::ListBox)
                .aria_label(label)
                .max_h(px(MAX_H))
                .overflow_y_scroll()
                .track_scroll(&self.suggestion_menu.scroll)
                .p_2()
                .children(rows)
                .into_any_element()
        };
        let composer = self.suggestion_menu.composer.clone();
        Some(
            v_flex()
                .id("composer-suggestions")
                .test_support()
                .absolute()
                .bottom(relative(1.))
                .left(px(INSET))
                .right(px(INSET))
                .mb(px(-OVERLAP))
                .pb(px(OVERLAP))
                .occlude()
                .rounded_t(px(16.))
                .border_1()
                .border_b_0()
                .border_color(cx.theme().input)
                .bg(theme::palette(cx).surface)
                .shadow_lg()
                // The caret stays in the message.
                .capture_any_mouse_down(|_, window, _| window.prevent_default())
                .on_mouse_down_out(cx.listener(
                    move |this, event: &gpui_kit::MouseDownEvent, _, cx| {
                        if !composer.get().contains(&event.position) {
                            this.dismiss_suggestions(cx);
                        }
                    },
                ))
                .child(body)
                .into_any_element(),
        )
    }

    fn suggestion_row(
        &self,
        row: Suggestion,
        kind: TriggerKind,
        active: bool,
        highlight: impl Fn(&MouseMoveEvent, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let icon = match &row.pick {
            Pick::Path(path) if path.ends_with('/') => Some(IconName::Folder),
            Pick::Path(_) => Some(IconName::File),
            Pick::Chat(_) => Some(IconName::MessagesSquare),
            Pick::Pull(pull) => Some(pull.icon()),
            Pick::Model(_) => Some(IconName::Bot),
            Pick::Project(_) => Some(IconName::Folder),
            _ => None,
        };
        let pick = row.pick.clone();
        let skill = match &row.pick {
            Pick::Skill(skill) => Some(skill.clone()),
            _ => None,
        };
        h_flex()
            .id(row.id())
            .test_support()
            .role(Role::ListBoxOption)
            .aria_selected(active)
            .aria_label(format!("{} {}", row.label, row.description))
            .flex_none()
            .min_h(px(28.))
            .gap_2()
            .px_2()
            .py(px(6.))
            .rounded(px(10.))
            .cursor_pointer()
            .on_mouse_move(highlight)
            .when(active, |row| {
                row.bg(cx.theme().accent)
                    .text_color(cx.theme().accent_foreground)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.pick_suggestion(pick.clone(), true, window, cx)
            }))
            .children(icon.map(|icon| Icon::new(icon).size(px(16.)).flex_none().text_color(muted)))
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.45))
                    .truncate()
                    .text_size(rems(0.75))
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(match (&row.pick, kind) {
                        (Pick::Skill(_), TriggerKind::Slash) => h_flex()
                            .child(div().text_color(muted).child("/skill:"))
                            .child(row.label)
                            .into_any_element(),
                        _ => row.label.into_any_element(),
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(rems(0.75))
                    .text_color(muted)
                    .child(row.description),
            )
            .when_some(skill, |element, skill| {
                let icon = match skill.source {
                    "Project" => IconName::Folder,
                    "Personal" => IconName::UserRound,
                    _ => IconName::Package,
                };
                let name = skill.name;
                element
                    .when(active && kind != TriggerKind::Slash, |element| {
                        element.child(
                            Button::new(SharedString::from(format!("skill-hide-{name}")))
                                .ghost()
                                .xsmall()
                                .label("Hide")
                                .accessibility_label(format!("Hide the skill {name}"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.hide_skill(&name, cx);
                                })),
                        )
                    })
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .px(px(6.))
                            .rounded(px(4.))
                            .bg(cx.theme().secondary)
                            .text_size(rems(0.75))
                            .text_color(cx.theme().secondary_foreground)
                            .child(Icon::new(icon).size(px(12.)))
                            .child(match kind {
                                TriggerKind::Slash => skill.source.to_owned(),
                                _ => format!("{} Skill", skill.source),
                            }),
                    )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    fn at_end(text: &str) -> Option<Trigger> {
        trigger_at(text, text.len())
    }

    #[test]
    fn the_word_at_the_caret_asks_for_suggestions() {
        let trigger = |kind, query: &str, range| {
            Some(Trigger {
                kind,
                query: query.into(),
                range,
            })
        };
        assert_eq!(at_end("/pl"), trigger(TriggerKind::Slash, "pl", 0..3));
        assert_eq!(at_end("see /mo"), trigger(TriggerKind::Slash, "mo", 4..7));
        assert_eq!(
            trigger_at("@src then", 4),
            trigger(TriggerKind::Path, "src", 0..4)
        );
        assert_eq!(at_end("(@src"), trigger(TriggerKind::Path, "src", 1..5));
        // A path, a finished word, an address and a line that is already named.
        for text in ["/usr/bin", "/plan ", "a@b", "@main.rs:12", "plain", ""] {
            assert_eq!(at_end(text), None, "{text}");
        }
        assert_eq!(
            at_end("use :de"),
            trigger(TriggerKind::SkillText, "de", 4..7)
        );
        assert_eq!(at_end(":"), trigger(TriggerKind::SkillText, "", 0..1));
        for text in [":)", "10:30", "note:", "::"] {
            assert_eq!(at_end(text), None, "{text}");
        }
        assert_eq!(at_end("see #12"), trigger(TriggerKind::Pull, "12", 4..7));
        assert_eq!(at_end("(#"), trigger(TriggerKind::Pull, "", 1..2));
        for text in ["a#1", "##", "# ", "#-"] {
            assert_eq!(at_end(text), None, "{text}");
        }
        assert_eq!(at_end("run $de"), trigger(TriggerKind::Skill, "de", 4..7));
        assert_eq!(at_end("$5.20"), None);
        // The rest of the word counts, also behind the caret.
        assert_eq!(trigger_at("/usr/bin", 4), None);
    }

    #[test]
    fn a_name_beats_a_description_and_letters_in_order() {
        let rank = |name, description| score(name, description, "re");
        let ranked = [
            rank("re", ""),
            rank("review", ""),
            rank("cross-review", ""),
            rank("spread", ""),
            rank("plan", "review it"),
            rank("rename-x", "").map(|_| 0).and(rank("rxe", "")),
        ];
        assert!(ranked.iter().all(Option::is_some));
        assert!(ranked.is_sorted_by(|a, b| a < b), "{ranked:?}");
        assert_eq!(rank("plan", "ask"), None);
    }

    /// Types `text` into the composer of a window with one chat.
    fn typed(
        cx: &mut TestAppContext,
        text: &str,
    ) -> (Entity<Workspace>, AnyWindowHandle, [tempfile::TempDir; 2]) {
        let (view, window, _, dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| {
                view.composer.update(cx, |state, cx| state.focus(w, cx))
            });
            w.render_frame(app);
            w.input(text, app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| w.render_frame(app))
            .unwrap();
        (view, window, dirs)
    }

    #[gpui_kit::test]
    fn a_colon_writes_a_skill_s_instructions_into_the_message(cx: &mut TestAppContext) {
        let (view, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let mut file = PathBuf::new();
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                let ix = view.agents.iter().position(|a| a.provider == "claude-code");
                view.agent_ix = ix.unwrap();
                let workdir = &view.open.as_ref().unwrap().workdir;
                let folder = workdir.join(".claude/skills/perihelion-test-ship");
                std::fs::create_dir_all(&folder).unwrap();
                file = folder.join("SKILL.md");
                std::fs::write(&file, "---\nname: perihelion-test-ship\n---\nShip it.").unwrap();
                view.composer.update(cx, |state, cx| state.focus(w, cx))
            });
            w.render_frame(app);
            w.input("now :perihelion-test-sh", app);
        })
        .unwrap();
        let settle = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            cx.update_window(window, |_, w, app| w.render_frame(app))
                .unwrap();
            cx.run_until_parked();
        };
        let enter = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, app| w.press("enter", app))
                .unwrap();
        };
        let text = |cx: &mut TestAppContext| {
            cx.update(|app| view.read(app).composer.read(app).value().to_string())
        };
        settle(cx);
        enter(cx);
        settle(cx);
        assert_eq!(text(cx), "now Ship it.");
        // A file that cannot be read leaves the draft as it was.
        cx.update_window(window, |_, w, app| w.input(" :perihelion-test-sh", app))
            .unwrap();
        settle(cx);
        std::fs::remove_file(&file).unwrap();
        enter(cx);
        settle(cx);
        assert_eq!(text(cx), "now Ship it. :perihelion-test-sh");
    }

    #[gpui_kit::test]
    fn arrows_move_enter_picks_and_escape_puts_the_list_away(cx: &mut TestAppContext) {
        let (view, window, _dirs) = typed(cx, "/re");
        let press = |key: &str, cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, app| {
                w.press(key, app);
                w.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, w, app| w.render_frame(app))
                .unwrap();
        };
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, app| w.render_frame(app))
                .unwrap()
        };
        let selected = |id: &'static str, cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, _| w.find(id).selected() == Some(true))
                .unwrap()
        };
        let shown = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, _| {
                w.try_find("composer-suggestions").is_some()
            })
            .unwrap()
        };
        // Review, Remember and Rename start with it, in the order of the list.
        assert!(selected("slash-/review", cx));
        press("down", cx);
        assert!(selected("slash-/remember", cx));
        press("up", cx);
        press("up", cx);
        assert!(!selected("slash-/review", cx), "it goes round");
        press("escape", cx);
        assert!(!shown(cx));
        // It stays away for this word only.
        cx.update_window(window, |_, w, app| w.input("m", app))
            .unwrap();
        cx.run_until_parked();
        draw(cx);
        assert!(!shown(cx));
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| view.clear_composer(w, cx));
            w.input("/rem", app);
        })
        .unwrap();
        cx.run_until_parked();
        draw(cx);
        assert!(shown(cx));
        // A command that wants text is written out; its text comes next.
        press("tab", cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.composer.read(cx).value().as_ref(), "/remember ");
            assert_eq!(view.composer.read(cx).cursor(), "/remember ".len());
        });
        assert!(!shown(cx));
    }

    #[gpui_kit::test]
    fn enter_runs_only_a_command_that_was_named_or_chosen(cx: &mut TestAppContext) {
        let (view, window, _dirs) = typed(cx, "/status");
        let press = |keys: &[&str], cx: &mut TestAppContext| {
            for key in keys {
                cx.update_window(window, |_, w, app| {
                    w.press(key, app);
                    w.render_frame(app);
                })
                .unwrap();
                cx.run_until_parked();
            }
        };
        let write = |text: &str, cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, app| {
                view.update(app, |view, cx| view.clear_composer(w, cx));
                w.input(text, app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, w, app| w.render_frame(app))
                .unwrap();
        };
        let picks = |cx: &mut TestAppContext| {
            view.read_with(cx, |view, cx| {
                let trigger = view.suggestion_trigger(cx).unwrap();
                let rows = view.suggestions(&trigger, cx);
                let active = view.active_suggestion(&trigger, &rows, cx);
                (rows[0].label.clone(), active)
            })
        };
        let text = |cx: &mut TestAppContext| {
            view.read_with(cx, |view, cx| view.composer.read(cx).value().to_string())
        };
        // Only a description mentions it: Enter leaves the message to the agent.
        assert_eq!(picks(cx), ("/spec".to_string(), None));
        let taken = cx
            .update_window(window, |_, w, app| {
                view.update(app, |view, cx| view.pick_active_suggestion(w, cx))
            })
            .unwrap();
        assert!(!taken);
        // Going to it with the arrows is a choice.
        press(&["down"], cx);
        assert_eq!(picks(cx).1, Some(0));
        // A name that fits elsewhere is written out, not run.
        write("/lan", cx);
        assert_eq!(picks(cx), ("/plan".to_string(), Some(0)));
        press(&["enter"], cx);
        assert_eq!(text(cx), "/plan ");
        assert_eq!(
            view.read_with(cx, |view, _| view.interaction_mode),
            InteractionMode::Default
        );
        write("/pla", cx);
        press(&["enter"], cx);
        assert_eq!(text(cx), "");
        assert_eq!(
            view.read_with(cx, |view, _| view.interaction_mode),
            InteractionMode::Plan
        );
        // Escape and Enter ran it; the next `/` shows its list again, from the top.
        write("/default", cx);
        press(&["escape", "enter"], cx);
        assert_eq!(text(cx), "");
        cx.update_window(window, |_, w, app| w.input("/", app))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(picks(cx).1, Some(0));
        press(&["down", "down"], cx);
        assert_eq!(picks(cx).1, Some(2));
        press(&["backspace", "/"], cx);
        assert_eq!(picks(cx).1, Some(0));
        // Nor does the highlight outlive the message it was in.
        press(&["down", "down"], cx);
        write("/", cx);
        assert_eq!(picks(cx).1, Some(0));
        // The letters of "model" in a message are not the model picker.
        for typed in ["train in /ml", "mount /dl"] {
            write(typed, cx);
            assert_eq!(picks(cx), ("/model".to_string(), None), "{typed}");
        }
        write("/ode", cx);
        press(&["enter"], cx);
        assert_eq!(text(cx), "/model ");
        assert!(!view.read_with(cx, |view, _| view.model_menu_open));
    }

    #[test]
    fn a_name_is_offered_once() {
        let row = |label: &str| Suggestion {
            label: label.to_owned(),
            description: String::new(),
            pick: Pick::Agent(label.to_owned()),
        };
        let rows = [row("/dup"), row("/dup"), row("/dupz")];
        let rows = ranked(rows.into_iter(), "dup", |row| {
            score(&row.label[1..], "", "dup")
        });
        assert_eq!(rows, [row("/dup"), row("/dupz")]);
    }

    #[gpui_kit::test]
    fn the_model_search_box_keeps_its_keys(cx: &mut TestAppContext) {
        let (view, window, _dirs) = typed(cx, "/re");
        cx.update_window(window, |_, w, app| {
            view.update(app, |view, cx| {
                view.open_model_menu(cx);
                view.model_search.update(cx, |state, cx| state.focus(w, cx));
            });
            w.render_frame(app);
            for key in ["down", "enter"] {
                w.press(key, app);
            }
        })
        .unwrap();
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.composer.read(cx).value().as_ref(), "/re");
            assert_eq!(view.suggestion_menu.active, None);
            assert_eq!(view.panel, Panel::Chat);
        });
    }

    #[gpui_kit::test]
    fn a_restored_draft_reads_the_files_and_skills_it_names(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (view, window, _dirs) = typed(cx, "hi");
        let restore = |text: &str, cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, app| {
                view.update(app, |view, cx| {
                    view.composer.update(cx, |state, cx| {
                        state.set_value(text.to_owned(), w, cx);
                        state.set_selected_range(text.len()..text.len(), cx);
                    });
                    cx.notify();
                });
                w.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        restore("@REA", cx);
        view.read_with(cx, |view, _| {
            let dir = &view.open.as_ref().unwrap().workdir;
            assert_eq!(view.mention_files.as_ref().map(|(at, _)| at), Some(dir));
        });
        restore("$probe", cx);
        view.read_with(cx, |view, _| {
            assert!(view.skills_are_current() && !view.skills_loading())
        });
        // Another agent has its own skills: the old ones are not offered.
        view.update(cx, |view, _| {
            view.agent_ix = (view.agent_ix + 1) % view.agents.len();
            assert!(view.skills_loading());
        });
        restore("$probe", cx);
        view.read_with(cx, |view, _| assert!(!view.skills_loading()));
    }

    #[gpui_kit::test]
    fn picking_never_drops_text_around_the_word(cx: &mut TestAppContext) {
        let (view, window, _dirs) = typed(cx, "fix the bug");
        let caret_and_pick = |text: &str, caret: usize, cx: &mut TestAppContext| -> String {
            cx.update_window(window, |_, w, app| {
                view.update(app, |view, cx| {
                    view.composer.update(cx, |state, cx| {
                        state.set_value(text.to_owned(), w, cx);
                        state.set_selected_range(caret..caret, cx);
                    });
                    assert!(view.pick_active_suggestion(w, cx), "{text}");
                    view.composer.read(cx).value().to_string()
                })
            })
            .unwrap()
        };
        assert_eq!(caret_and_pick("/pla fix it", 4, cx), "/plan fix it");
        view.update(cx, |view, _| {
            let dir = view.open.as_ref().unwrap().workdir.clone();
            let files = vec!["src/main.rs".to_string(), "src/".to_string()];
            view.mention_files = Some((dir, Rc::new(files)));
        });
        // With a slash: the project is offered too, and its random name may hold any letters.
        assert_eq!(
            caret_and_pick("look at @src/m and fix", 14, cx),
            "look at @src/main.rs and fix"
        );
        assert_eq!(caret_and_pick("in @src/", 8, cx), "in @src/ ");
        // In the middle of a message only the model picker opens.
        assert_eq!(caret_and_pick("fix /mod now", 8, cx), "fix  now");
        assert!(view.read_with(cx, |view, _| view.model_menu_open));
    }

    #[gpui_kit::test]
    fn skills_are_offered_by_the_picked_agent(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (view, window, _dirs) = typed(cx, "fix it");
        let write = |text: &str, cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, app| {
                view.update(app, |view, cx| {
                    view.clear_composer(w, cx);
                    view.composer.update(cx, |state, cx| state.focus(w, cx));
                });
                w.render_frame(app);
                w.input(text, app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, w, app| w.render_frame(app))
                .unwrap();
        };
        let found = |id: &'static str, cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, _| w.try_find(id).is_some())
                .unwrap()
        };
        let agent = |provider: &str, cx: &mut TestAppContext| {
            view.update(cx, |view, _| {
                let ix = view.agents.iter().position(|a| a.provider == provider);
                view.agent_ix = ix.unwrap();
            })
        };
        view.read_with(cx, |view, _| {
            for root in [".claude/skills", ".agents/skills"] {
                let folder = view.open.as_ref().unwrap().workdir.join(root);
                std::fs::create_dir_all(folder.join("perihelion-test-ship")).unwrap();
                std::fs::write(
                    folder.join("perihelion-test-ship/SKILL.md"),
                    "---\ndescription: Ship it\n---\n",
                )
                .unwrap();
            }
        });
        agent("claude-code", cx);
        write("$5", cx);
        assert!(!found("composer-suggestions", cx), "money");
        write("$perihelion-test", cx);
        assert!(found("skill-perihelion-test-ship", cx));
        write("/perihelion-test", cx);
        assert!(found("skill-perihelion-test-ship", cx));
        write("/skill:perihelion-test", cx);
        assert!(found("skill-perihelion-test-ship", cx));
        // "Show skills in slash menu" off leaves them to `$`.
        view.update(cx, |view, _| {
            view.settings.show_skills_in_slash_menu = false
        });
        write("/perihelion-test", cx);
        assert!(!found("skill-perihelion-test-ship", cx));
        write("$perihelion-test", cx);
        assert!(found("skill-perihelion-test-ship", cx));
        view.update(cx, |view, _| view.settings.show_skills_in_slash_menu = true);
        // Claude runs a skill only at the start of a message, Codex anywhere.
        write("fix $perihelion-test", cx);
        assert!(!found("skill-perihelion-test-ship", cx));
        agent("codex", cx);
        write("fix $perihelion-test", cx);
        assert!(found("skill-perihelion-test-ship", cx));
        // The highlight stays on a skill whose details were read again.
        view.update(cx, |view, cx| {
            let trigger = view.suggestion_trigger(cx).unwrap();
            let mut rows = view.suggestions(&trigger, cx);
            view.suggestion_menu.active = Some((trigger.clone(), rows[0].id()));
            if let Pick::Skill(skill) = &mut rows[0].pick {
                skill.source = "Provider";
            }
            assert_eq!(view.chosen_suggestion(&trigger, &rows), Some(0));
        });
        cx.update_window(window, |_, w, app| w.press("enter", app))
            .unwrap();
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            let text = view.composer.read(cx).value();
            assert_eq!(text.as_ref(), "fix $perihelion-test-ship ");
        });
        // Hiding one takes it out of both lists, and does not pick it.
        write("$perihelion-test", cx);
        cx.update_window(window, |_, w, app| {
            w.click("skill-hide-perihelion-test-ship", app)
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| w.render_frame(app))
            .unwrap();
        assert!(!found("skill-perihelion-test-ship", cx));
        view.read_with(cx, |view, cx| {
            assert_eq!(view.composer.read(cx).value().as_ref(), "$perihelion-test");
        });
    }
}
