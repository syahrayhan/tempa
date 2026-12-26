//! Pure helpers: text, time, slash commands, ordering. Unit tests live here.

use super::*;

/// `PR #12`, or `PR #12 (3/3)` once CI checks are known.
pub(super) fn pr_badge(number: u64, checks: &[perihelion_git::PrCheck]) -> String {
    if checks.is_empty() {
        return format!("PR #{number}");
    }
    let passing = checks
        .iter()
        .filter(|check| check.state.eq_ignore_ascii_case("success"))
        .count();
    format!("PR #{number} ({passing}/{})", checks.len())
}

pub(super) fn is_model_option(option: &ConfigOption) -> bool {
    option.id == "model" || option.category.as_deref() == Some("model")
}

pub(super) fn is_tuning_option(id: &str, category: Option<&str>) -> bool {
    TUNING_OPTIONS.contains(&id)
        || category.is_some_and(|category| TUNING_OPTIONS.contains(&category))
}

/// An option in T3 Code's words: reasoning effort is "Reasoning" and its
/// `xhigh` level "Extra High".
pub(super) fn in_t3_words(mut spec: OptionSpec) -> OptionSpec {
    if ["effort", "reasoning_effort", "effortLevel"].contains(&spec.id.as_str()) {
        spec.label = "Reasoning".to_owned();
        for (value, label) in &mut spec.values {
            if value == "xhigh" {
                *label = "Extra High".to_owned();
            }
        }
    }
    spec
}

/// Whether `option` can be set to `value`; one without choices takes any.
pub(super) fn offers(option: &ConfigOption, value: &str) -> bool {
    option.options.is_empty() || option.options.iter().any(|c| c.value == value)
}

/// A readable name for a model id that has no label.
pub(super) fn model_label(id: &str) -> String {
    if id == "default" {
        "Default model".to_string()
    } else {
        id.to_string()
    }
}

/// The model shown in the composer. An explicit pick wins, then the preset's
/// model, then the model the running agent reports. OpenCode lists its models
/// only in `configOptions`, so the last step is what makes its model visible.
pub(super) fn resolve_active_model(
    selected: Option<&String>,
    choice: Option<&AgentChoice>,
    config: Option<&SessionConfig>,
) -> Option<String> {
    if let Some(model) = selected.filter(|m| m.as_str() != "default") {
        return Some(model.clone());
    }
    let choice = choice?;
    if choice.model != "default" {
        return Some(choice.model.clone());
    }
    config
        .and_then(|c| c.config_options.iter().find(|o| is_model_option(o)))
        .map(|o| o.current_value.clone())
        .filter(|v| !v.is_empty())
        .or_else(|| Some(choice.model.clone()))
}

/// Whether every word of `query` (already lower-cased) appears in one of
/// `fields`, ignoring case. An empty query matches everything.
pub(super) fn matches_search(query: &str, fields: &[&str]) -> bool {
    let haystack = fields.join(" ").to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(word))
}

/// `text` with the plan-mode instruction in front, unless it already has it.
pub(super) fn with_plan_prefix(text: &str, mode: InteractionMode) -> String {
    if mode == InteractionMode::Plan && !text.starts_with(PLAN_PREFIX) {
        format!("{PLAN_PREFIX}{text}")
    } else {
        text.to_string()
    }
}

/// `text` nobody typed never starts like a command: agents read a leading `/`
/// or `$` as one.
pub(super) fn as_plain_message(typed: bool, text: String) -> String {
    if !typed && starts_like_command(&text) {
        format!("Message from another agent:\n{text}")
    } else {
        text
    }
}

/// Whether an agent would read `text` as a command or a skill.
pub(super) fn starts_like_command(text: &str) -> bool {
    // Blank and invisible characters in front don't hide a command. Hangul
    // fillers count as letters but show nothing.
    let seen = text.trim_start_matches(|c: char| {
        !(c.is_ascii_graphic() || c.is_alphanumeric())
            || matches!(c, '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}')
    });
    seen.starts_with(['/', '$'])
}

fn is_plan_mode(mode: &perihelion_acp::ModeOption) -> bool {
    mode.id.to_lowercase().contains("plan") || mode.name.to_lowercase().contains("plan")
}

/// Whether the agent has a plan mode of its own.
pub(super) fn has_plan_mode(config: &SessionConfig) -> bool {
    config.available_modes.iter().any(is_plan_mode)
}

/// Whether the session says it is in its plan mode now.
pub(super) fn in_plan_mode(config: &SessionConfig) -> bool {
    config.available_modes.iter().any(|mode| {
        is_plan_mode(mode) && config.current_mode_id.as_deref() == Some(mode.id.as_str())
    })
}

/// The answer a permission rule gives: its `AllowOnce` or `RejectOnce` option,
/// so a rule never grants or refuses for good inside the agent. A deny rule
/// with no reject option cancels the request instead; an allow rule with no
/// allow-once option leaves the request to the user.
pub(super) fn rule_decision(
    action: RuleAction,
    options: &[PermissionOption],
) -> Option<PermissionDecision> {
    let wanted = match action {
        RuleAction::Allow => PermissionKind::AllowOnce,
        RuleAction::Deny => PermissionKind::RejectOnce,
    };
    match options.iter().find(|option| option.kind == wanted) {
        Some(option) => Some(PermissionDecision::Selected(option.id.clone())),
        None if action == RuleAction::Deny => Some(PermissionDecision::Cancelled),
        None => None,
    }
}

/// Consecutive trace steps this long fold into one summary row.
pub(super) const TRACE_RUN_MIN: usize = 3;

fn is_trace(kind: ItemKind) -> bool {
    matches!(
        kind,
        ItemKind::Reasoning | ItemKind::CommandExecution | ItemKind::ToolCall
    )
}

/// Index ranges of runs of at least `min` consecutive trace items.
pub(super) fn trace_runs<'a>(
    items: impl IntoIterator<Item = &'a Item>,
    min: usize,
) -> Vec<std::ops::Range<usize>> {
    let mut runs = Vec::new();
    let mut start = None;
    let traces = items.into_iter().map(|item| is_trace(item.kind));
    // The `false` at the end closes a run that reaches it.
    for (ix, trace) in traces.chain([false]).enumerate() {
        match (trace, start) {
            (true, None) => start = Some(ix),
            (false, Some(from)) => {
                if ix - from >= min {
                    runs.push(from..ix);
                }
                start = None;
            }
            _ => {}
        }
    }
    runs
}

/// "Ran 26 commands, used 3 tools, thought twice" for a folded run.
pub(super) fn trace_summary<'a>(items: impl IntoIterator<Item = &'a Item>) -> String {
    let items: Vec<&Item> = items.into_iter().collect();
    let count = |kind| items.iter().filter(|item| item.kind == kind).count();
    let counted = |verb: &str, n: usize, noun: &str| match n {
        0 => None,
        1 => Some(format!("{verb} 1 {noun}")),
        n => Some(format!("{verb} {n} {noun}s")),
    };
    let thought = match count(ItemKind::Reasoning) {
        0 => None,
        1 => Some("thought once".to_string()),
        2 => Some("thought twice".to_string()),
        n => Some(format!("thought {n} times")),
    };
    let text = [
        counted("ran", count(ItemKind::CommandExecution), "command"),
        counted("used", count(ItemKind::ToolCall), "tool"),
        thought,
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ");
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Number of failed steps in a run.
pub(super) fn trace_failures<'a>(items: impl IntoIterator<Item = &'a Item>) -> usize {
    items
        .into_iter()
        .filter(|item| item.status == ItemStatus::Failed)
        .count()
}

/// Replaces the entry with the same id, or inserts `item` where its creation
/// time puts it: an item first seen late (a tool call that was already running
/// when the thread was reopened) still lands in reading order.
pub(super) fn upsert(items: &mut Vec<Item>, item: Item) -> usize {
    if let Some(ix) = items.iter().position(|existing| existing.id == item.id) {
        items[ix] = item;
        return ix;
    }
    let at = items.partition_point(|existing| existing.created_at <= item.created_at);
    items.insert(at, item);
    at
}

/// A thread title from the first prompt: its first line, shortened.
pub(super) fn title_from(text: &str) -> String {
    let text = text.strip_prefix(PLAN_PREFIX).unwrap_or(text);
    let text = words_of(text);
    let line = text.lines().next().unwrap_or_default().trim();
    let mut title: String = line.chars().take(48).collect();
    if line.chars().count() > 48 {
        title.push('…');
    }
    if title.is_empty() {
        UNTITLED.to_string()
    } else {
        title
    }
}

/// An `@path` reference; a path with whitespace is quoted as `@"path"`.
pub(super) fn mention_ref(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}\"")
    } else {
        format!("@{path}")
    }
}

/// `text` behind a line of `@path` references for the attached files.
pub(super) fn with_attachments(text: &str, files: &[String]) -> String {
    if files.is_empty() {
        return text.to_string();
    }
    let refs: Vec<String> = files.iter().map(|file| mention_ref(file)).collect();
    format!("{}\n\n{text}", refs.join(" "))
}

pub(super) use perihelion_core::only_attachment_references as only_mentions;

/// The part of a streaming assistant message that `mode` shows.
pub(super) fn streamed_text(mode: StreamingMode, text: &str) -> &str {
    match mode {
        StreamingMode::Live => text,
        StreamingMode::Paragraphs => text.rfind("\n\n").map_or("", |end| &text[..end]),
        StreamingMode::OnFinish => "",
    }
}

/// What a sent message says: its typed words, or its first comment when it has only files.
pub(super) fn words_of(sent: &str) -> std::borrow::Cow<'_, str> {
    match perihelion_core::plain_citations(sent) {
        std::borrow::Cow::Borrowed(sent) => typed_words(sent),
        std::borrow::Cow::Owned(sent) => typed_words(&sent).into_owned().into(),
    }
}

fn typed_words(sent: &str) -> std::borrow::Cow<'_, str> {
    let (prompt, mut comments) = crate::review_comment::split_comments(sent);
    let (prompt, references) = super::references::split_references(prompt);
    if !comments.is_empty() && (prompt.is_empty() || only_mentions(prompt)) {
        return comments.swap_remove(0).text.into();
    }
    if let Some(first) = references.first()
        && (prompt.is_empty() || only_mentions(prompt))
    {
        return first.title().to_owned().into();
    }
    without_attachment_line(prompt).into()
}

/// `text` without a leading line made only of `@path` references, when words
/// follow it.
pub(super) fn without_attachment_line(text: &str) -> &str {
    let Some((first, rest)) = text.split_once('\n') else {
        return text;
    };
    let only_refs = only_mentions(first);
    if only_refs && !rest.trim().is_empty() {
        rest.trim_start()
    } else {
        text
    }
}

/// How an attached file is named in the prompt: relative to the checkout when
/// it lives there.
pub(super) fn attachment_label(path: &std::path::Path, workdir: &std::path::Path) -> String {
    path.strip_prefix(workdir)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// The viewer layout a saved preference opens the review with.
pub(super) fn diff_mode_for(layout: DiffLayout) -> DiffMode {
    match layout {
        DiffLayout::Unified => DiffMode::Unified,
        DiffLayout::Split => DiffMode::Split,
    }
}

/// The key a favorite model is saved under.
pub(crate) fn favorite_key(provider: &str, model_id: &str) -> String {
    format!("{provider}/{model_id}")
}

/// Leaves out what the instance hides, except what `held` says is in use, and
/// puts the rest in the user's order.
pub(super) fn picker_models(
    mut models: Vec<(String, String)>,
    own: Option<&perihelion_engine::InstanceSettings>,
    held: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let Some(own) = own else {
        return models;
    };
    models.retain(|(id, _)| !own.hidden_models.contains(id) || held(id));
    models.sort_by_key(|(id, _)| {
        let at = own.model_order.iter().position(|m| m == id);
        at.unwrap_or(usize::MAX)
    });
    models
}

/// `(id, label, favorite)` for each model, favorites first.
pub(super) fn arrange_models(
    models: Vec<(String, String)>,
    favorites: &[String],
    provider: &str,
) -> Vec<(String, String, bool)> {
    let (starred, rest): (Vec<_>, Vec<_>) = models
        .into_iter()
        .map(|(id, label)| {
            let favorite = favorites.contains(&favorite_key(provider, &id));
            (id, label, favorite)
        })
        .partition(|(_, _, favorite)| *favorite);
    starred.into_iter().chain(rest).collect()
}

/// Indexes of `keys` in the order the preference asks for.
pub(super) fn project_order(keys: &[ProjectKey], order: ProjectOrder) -> Vec<usize> {
    let mut ix: Vec<usize> = (0..keys.len()).collect();
    match order {
        ProjectOrder::Oldest => ix.sort_by_key(|&i| keys[i].created_at),
        ProjectOrder::Name => ix.sort_by(|&a, &b| keys[a].name.cmp(&keys[b].name)),
        ProjectOrder::Recent => ix.sort_by_key(|&i| std::cmp::Reverse(keys[i].last_used)),
    }
    // Pinned folders stay above the others and archived ones go below.
    ix.sort_by_key(|&i| (keys[i].meta.archived, !keys[i].meta.pinned));
    ix
}

/// A command typed in the composer after `/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SlashCommand {
    Plan,
    Default,
    Review,
    Memory,
    Remember,
    Explorer,
    Terminal,
    Settings,
    Fork,
    Push,
    New,
    Delegate,
    Compare,
    Clear,
    Rename,
    Export,
    Model,
    Agent,
    Goal,
    CrossReview,
    Import,
    Spec,
    Tour,
    Btw,
    Multitask,
    Ship,
    Update,
    Continue,
    UsageLimits,
}

impl SlashCommand {
    pub(super) const ALL: [SlashCommand; 29] = [
        SlashCommand::Plan,
        SlashCommand::Default,
        SlashCommand::Review,
        SlashCommand::Memory,
        SlashCommand::Remember,
        SlashCommand::Explorer,
        SlashCommand::Terminal,
        SlashCommand::Settings,
        SlashCommand::Fork,
        SlashCommand::Push,
        SlashCommand::New,
        SlashCommand::Delegate,
        SlashCommand::Compare,
        SlashCommand::Clear,
        SlashCommand::Rename,
        SlashCommand::Export,
        SlashCommand::Model,
        SlashCommand::Agent,
        SlashCommand::Goal,
        SlashCommand::CrossReview,
        SlashCommand::Import,
        SlashCommand::Spec,
        SlashCommand::Tour,
        SlashCommand::Btw,
        SlashCommand::Multitask,
        SlashCommand::Ship,
        SlashCommand::Update,
        SlashCommand::Continue,
        SlashCommand::UsageLimits,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            SlashCommand::Plan => "/plan",
            SlashCommand::Default => "/default",
            SlashCommand::Review => "/review",
            SlashCommand::Memory => "/memory",
            SlashCommand::Remember => "/remember",
            SlashCommand::Explorer => "/explorer",
            SlashCommand::Terminal => "/terminal",
            SlashCommand::Settings => "/settings",
            SlashCommand::Fork => "/fork",
            SlashCommand::Push => "/push",
            SlashCommand::New => "/new",
            SlashCommand::Delegate => "/delegate",
            SlashCommand::Compare => "/compare",
            SlashCommand::Clear => "/clear",
            SlashCommand::Rename => "/rename",
            SlashCommand::Export => "/export",
            SlashCommand::Model => "/model",
            SlashCommand::Agent => "/agent",
            SlashCommand::Goal => "/goal",
            SlashCommand::CrossReview => "/crossreview",
            SlashCommand::Import => "/import",
            SlashCommand::Spec => "/spec",
            SlashCommand::Tour => "/tour",
            SlashCommand::Btw => "/btw",
            SlashCommand::Multitask => "/multitask",
            SlashCommand::Ship => "/ship",
            SlashCommand::Update => "/update",
            SlashCommand::Continue => "/continue",
            SlashCommand::UsageLimits => "/usage-limits",
        }
    }

    pub(super) fn description(self) -> &'static str {
        match self {
            SlashCommand::Plan => "Switch to Plan mode, and send any text after it",
            SlashCommand::Default => "Switch to Default mode, and send any text after it",
            SlashCommand::Review => "Open Diff Review",
            SlashCommand::Memory => "Open project memory",
            SlashCommand::Remember => "Remember a note for all agents in this project",
            SlashCommand::Explorer => "Toggle the file explorer",
            SlashCommand::Terminal => "Toggle the terminal",
            SlashCommand::Settings => "Open Settings",
            SlashCommand::UsageLimits => "Show the current model's usage limits",
            SlashCommand::Fork => "Fork the current thread",
            SlashCommand::Push => "Push the current branch",
            SlashCommand::New => "Start a new chat",
            SlashCommand::Delegate => "Delegate a task to a subagent thread",
            SlashCommand::Compare => "Send one task to several agents and compare the results",
            SlashCommand::Clear => "Clear the composer and attachments",
            SlashCommand::Rename => "Rename the open thread",
            SlashCommand::Export => "Export the thread as Markdown to Downloads",
            SlashCommand::Model => "Pick a model, or switch with /model <name>",
            SlashCommand::Agent => "List agents, or switch with /agent <name>",
            SlashCommand::Goal => {
                "Work until the project check passes: /goal <task>, then pause, resume or clear"
            }
            SlashCommand::CrossReview => {
                "Have another agent review these changes: /crossreview [agent]"
            }
            SlashCommand::Import => {
                "Import an agent's earlier sessions in this project: /import [agent]"
            }
            SlashCommand::Spec => {
                "Spec first: /spec <feature>, then /spec for each next task, /spec status"
            }
            SlashCommand::Tour => {
                "Have the agent walk you through this branch's changes: /tour [focus]"
            }
            SlashCommand::Btw => "Ask a side question without interrupting the agent",
            SlashCommand::Multitask => {
                "Split a task into parts that subagents build in parallel: /multitask <task>"
            }
            SlashCommand::Ship => {
                "Push, open a PR, fix failing checks and merge: /ship, or /ship stop"
            }
            SlashCommand::Update => {
                "Merge the base branch into this chat's branch; the agent resolves conflicts"
            }
            SlashCommand::Continue => {
                "Continue the turn that stopped when Perihelion closed, with the same agent"
            }
        }
    }

    /// Whether the command does nothing useful without text after its name.
    pub(super) fn needs_text(self) -> bool {
        matches!(
            self,
            SlashCommand::Goal
                | SlashCommand::Btw
                | SlashCommand::Multitask
                | SlashCommand::Remember
        )
    }

    /// Whether the command reads text after its name.
    pub(super) fn takes_args(self) -> bool {
        matches!(
            self,
            SlashCommand::Model
                | SlashCommand::Plan
                | SlashCommand::Default
                | SlashCommand::Agent
                | SlashCommand::Remember
                | SlashCommand::Compare
                | SlashCommand::Goal
                | SlashCommand::CrossReview
                | SlashCommand::Import
                | SlashCommand::Spec
                | SlashCommand::Tour
                | SlashCommand::Btw
                | SlashCommand::Multitask
                | SlashCommand::Ship
        )
    }
}

/// The command `text` spells out in full.
pub(super) fn slash_exact(text: &str) -> Option<SlashCommand> {
    let typed = text.trim().to_lowercase();
    // T3's other name for the side chat.
    if typed == "/side" {
        return Some(SlashCommand::Btw);
    }
    SlashCommand::ALL
        .into_iter()
        .find(|command| command.name() == typed)
}

/// The command `text` spells out, with the text after its name. Only
/// commands that [`SlashCommand::takes_args`] accept trailing words.
pub(super) fn slash_parse(text: &str) -> Option<(SlashCommand, String)> {
    let text = text.trim();
    let (name, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let command = slash_exact(name)?;
    let args = args.trim();
    (args.is_empty() || command.takes_args()).then(|| (command, args.to_string()))
}

/// The memories that went into a user message's prompt, from its `detail`.
/// Missing or malformed detail yields none.
pub(super) fn memories_used(item: &Item) -> Vec<perihelion_engine::UsedMemory> {
    item.detail
        .as_ref()
        .and_then(|detail| detail.get("memories_used"))
        .and_then(|used| serde_json::from_value(used.clone()).ok())
        .unwrap_or_default()
}

/// Seconds east of UTC from a `date +%z` value such as `+0530` or `-0800`.
pub(super) fn parse_utc_offset(text: &str) -> Option<i64> {
    let text = text.trim();
    let sign = match text.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = &text[1..];
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = digits[..2].parse().ok()?;
    let minutes: i64 = digits[2..].parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

static LOCAL_OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();

/// The machine's UTC offset in milliseconds, UTC until it was read.
pub(super) fn local_offset_ms() -> i64 {
    LOCAL_OFFSET.get().copied().unwrap_or_default()
}

/// The local time of day of `at` (milliseconds since 1970), as "Time format" asks.
pub(crate) fn local_clock(at: i64) -> String {
    let (hour, minute) = clock_at(at, local_offset_ms());
    perihelion_engine::time_of_day(hour, minute)
}

fn clock_at(at: i64, offset_ms: i64) -> (i64, i64) {
    let minutes = (at + offset_ms).div_euclid(60_000).rem_euclid(24 * 60);
    (minutes / 60, minutes % 60)
}

/// Whether a clock pattern counts to twelve: ICU's `h a`, or `%I:%M %p`.
#[cfg(any(not(target_os = "macos"), test))]
fn counts_to_twelve(t_fmt: &str) -> bool {
    ["%I", "%l", "%r", "%p"].iter().any(|p| t_fmt.contains(p))
}

/// Asks the computer whether it writes times with AM and PM: macOS's own
/// "24-hour time", and the locale elsewhere. Call it off the UI thread.
pub(super) fn read_system_clock() {
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{NSDateFormatter, NSLocale, ns_string};
        // "j" is the hour as this Mac writes it, with its "24-hour time" switch.
        let pattern = NSDateFormatter::dateFormatFromTemplate_options_locale(
            ns_string!("j"),
            0,
            Some(&NSLocale::currentLocale()),
        );
        let twelve = pattern.is_some_and(|pattern| pattern.to_string().contains('a'));
        perihelion_engine::set_system_twelve_hour(twelve);
    }
    // Windows has no `locale`, and keeps 24-hour.
    #[cfg(not(target_os = "macos"))]
    if let Ok(out) = std::process::Command::new("locale").arg("t_fmt").output() {
        perihelion_engine::set_system_twelve_hour(counts_to_twelve(&String::from_utf8_lossy(
            &out.stdout,
        )));
    }
}

/// Asks the system for the UTC offset once. Starts a process, so call it off
/// the UI thread.
pub(super) fn read_local_offset() {
    LOCAL_OFFSET.get_or_init(|| {
        std::process::Command::new("date")
            .arg("+%z")
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| parse_utc_offset(&String::from_utf8_lossy(&out.stdout)))
            .map_or(0, |seconds| seconds * 1000)
    });
}

/// Opens `path` in the system file manager.
pub(super) fn reveal_in_file_manager(path: &str) {
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(all(unix, not(target_os = "macos")))]
    let program = "xdg-open";
    if let Err(error) = std::process::Command::new(program).arg(path).spawn() {
        log::warn!("could not reveal {path}: {error}");
    }
}

/// How long ago `then` was, as the sidebar shows it.
pub(crate) fn age(now: i64, then: i64) -> String {
    let minutes = (now - then).max(0) / 60_000;
    match minutes {
        0 => "now".to_string(),
        1..=59 => format!("{minutes}m"),
        60..=1439 => format!("{}h", minutes / 60),
        _ => format!("{}d", minutes / 1440),
    }
}

/// The last two components of `path`, enough to tell worktrees apart.
pub(crate) fn short_path(path: &std::path::Path) -> String {
    let parts: Vec<_> = path
        .components()
        .rev()
        .take(2)
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts.into_iter().rev().collect::<Vec<_>>().join("/")
}

/// `6800` as `6.8k`.
pub(super) fn compact(value: u64) -> String {
    if value >= 1000 {
        format!("{:.1}k", value as f64 / 1000.)
    } else {
        value.to_string()
    }
}

/// What a thread's agents have cost so far, in millionths of the currency,
/// summed over its sessions. `None` when no agent reported a cost, or when
/// they reported in more than one currency.
pub(super) fn thread_cost(sessions: &[ProviderSession]) -> Option<(i64, String)> {
    let mut total: Option<(i64, String)> = None;
    for session in sessions {
        let (Some(micros), Some(currency)) = (session.cost_micros, &session.cost_currency) else {
            continue;
        };
        match &mut total {
            None => total = Some((micros, currency.clone())),
            Some((sum, seen)) if seen == currency => *sum = sum.saturating_add(micros),
            Some(_) => return None,
        }
    }
    total
}

/// A cost for the status line: "$0.42", "<$0.01", or "1.20 EUR".
pub(super) fn format_cost(micros: i64, currency: &str) -> String {
    let amount = micros as f64 / 1_000_000.0;
    let symbol = match currency {
        "USD" => Some("$"),
        "EUR" => Some("\u{20ac}"),
        "GBP" => Some("\u{a3}"),
        _ => None,
    };
    match symbol {
        Some(symbol) if micros > 0 && amount < 0.01 => format!("<{symbol}0.01"),
        Some(symbol) => format!("{symbol}{amount:.2}"),
        None => format!("{amount:.2} {currency}"),
    }
}

/// Lines of terminal output "Send to chat" takes.
pub(super) const TERMINAL_EXCERPT_LINES: usize = 200;

/// Terminal output as a block for the composer, fenced with more backticks
/// than any run inside it so the output can't close the fence early.
pub(super) fn terminal_excerpt(output: &str, label: &str) -> String {
    let longest_run = output.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest_run.max(2) + 1);
    format!("Output from the terminal ({label}):\n\n{fence}\n{output}\n{fence}\n")
}

/// The handoff token cap in effect, for the "used / cap" readout.
pub(super) fn perihelion_engine_token_cap() -> u64 {
    perihelion_handoff::token_cap_from_env() as u64
}

/// The id of the `(id, label)` choice `query` names: an exact id or label,
/// else the only one containing it (case-insensitive).
pub(super) fn pick_by_name(choices: &[(String, String)], query: &str) -> Option<String> {
    let query = query.to_lowercase();
    if let Some((id, _)) = choices
        .iter()
        .find(|(id, label)| id.to_lowercase() == query || label.to_lowercase() == query)
    {
        return Some(id.clone());
    }
    let mut hits = choices.iter().filter(|(id, label)| {
        id.to_lowercase().contains(&query) || label.to_lowercase().contains(&query)
    });
    let first = hits.next()?;
    hits.next().is_none().then(|| first.0.clone())
}

/// Sends a prompt, as text alone or text followed by those of `media` the
/// agent advertised it takes.
pub(super) fn send_prompt(
    connection: &AgentConnection,
    session_id: &str,
    text: &str,
    media: &[PromptBlock],
) -> perihelion_acp::Result<()> {
    let taken: Vec<_> = media
        .iter()
        .filter(|block| match block {
            PromptBlock::Audio { .. } => connection.supports_audio(),
            _ => connection.supports_images(),
        })
        .collect();
    if taken.is_empty() {
        return connection.prompt(session_id, text);
    }
    let mut blocks = vec![PromptBlock::Text(text.to_string())];
    blocks.extend(taken.into_iter().cloned());
    connection.prompt_blocks(session_id, &blocks)
}

/// Whether `memory` fits the lower-cased filter `query`: its text or its anchor.
pub(super) fn memory_matches(memory: &Memory, query: &str) -> bool {
    query.is_empty()
        || memory.text.to_lowercase().contains(query)
        || memory.anchor.as_ref().is_some_and(|anchor| {
            anchor.path.to_lowercase().contains(query)
                || anchor
                    .symbol
                    .as_ref()
                    .is_some_and(|symbol| symbol.to_lowercase().contains(query))
        })
}

/// Notice shown after the first quit press of a double-press quit.
pub(super) fn quit_notice() -> &'static str {
    if cfg!(target_os = "macos") {
        "Press ⌘Q again to quit"
    } else {
        "Press Ctrl+Q again to quit"
    }
}

/// Largest image sent inline to an agent.
pub(super) const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

/// MIME type of an image file the agent can take inline, by extension.
pub(super) fn image_mime(path: &std::path::Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

/// Most WAV audio sent inline with one message, as T3 Code allows ACP agents.
pub(super) const MAX_AUDIO_BYTES: u64 = 10 * 1024 * 1024;

pub(super) fn is_wav(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
}

/// Splits attached files into images and recordings small enough to send inline
/// (as absolute paths) and everything else, which stays an `@path` reference.
pub(super) fn split_images(
    files: &[String],
    workdir: &std::path::Path,
) -> (Vec<PathBuf>, Vec<String>) {
    let mut images = Vec::new();
    let mut others = Vec::new();
    let mut audio = 0;
    for file in files {
        let path = workdir.join(file);
        // A folder named like a picture or a recording travels as its path.
        let size = std::fs::metadata(&path)
            .ok()
            .filter(|meta| meta.is_file())
            .map_or(u64::MAX, |meta| meta.len());
        let inline = if is_wav(&path) {
            let fits = size <= MAX_AUDIO_BYTES - audio;
            if fits {
                audio += size;
            }
            fits
        } else {
            image_mime(&path).is_some() && size <= MAX_IMAGE_BYTES
        };
        if inline {
            images.push(path);
        } else {
            others.push(file.clone());
        }
    }
    (images, others)
}

/// Reads and encodes `paths` as image and audio prompt blocks. Unreadable files are
/// logged and skipped.
pub(super) fn encode_images(paths: &[PathBuf]) -> Vec<PromptBlock> {
    paths
        .iter()
        .filter_map(|path| {
            let mime = if is_wav(path) {
                None
            } else {
                Some(image_mime(path)?)
            };
            match std::fs::read(path) {
                Ok(bytes) => Some(match mime {
                    Some(mime) => PromptBlock::Image {
                        mime_type: mime.to_string(),
                        data_base64: base64_encode(&bytes),
                    },
                    None => PromptBlock::Audio {
                        mime_type: "audio/wav".to_string(),
                        data_base64: base64_encode(&bytes),
                    },
                }),
                Err(error) => {
                    log::warn!("couldn't read attachment {}: {error}", path.display());
                    None
                }
            }
        })
        .collect()
}

pub(super) use perihelion_engine::base64_encode;

/// A thread as Markdown: a title, then each message and tool step.
pub(super) fn export_thread_markdown(title: &str, items: &[Item]) -> String {
    let mut out = format!("# {title}\n");
    for item in items {
        let text = item.text.trim();
        let (heading, body) = match item.kind {
            ItemKind::UserMessage => ("User", perihelion_core::plain_citations(text).into()),
            // Fenced, so a page's words are neither Markdown nor links.
            ItemKind::AssistantMessage if perihelion_engine::html_render_of(item).is_some() => {
                let mut fence = "```".to_owned();
                while text.contains(&fence) {
                    fence.push('`');
                }
                ("Assistant", format!("{fence}text\n{text}\n{fence}"))
            }
            ItemKind::AssistantMessage => ("Assistant", text.to_string()),
            ItemKind::ProposedPlan => ("Plan", text.to_string()),
            ItemKind::Error => ("Error", text.to_string()),
            ItemKind::CommandExecution => ("Command", format!("```\n{text}\n```")),
            ItemKind::FileChange => ("File change", text.to_string()),
            ItemKind::ToolCall => ("Tool", text.to_string()),
            // Reasoning is private to the model; markers and interrupts are UI.
            _ => continue,
        };
        if body.is_empty() {
            continue;
        }
        out.push_str(&format!("\n## {heading}\n\n{body}\n"));
    }
    out
}

/// File-name part of a thread title: lower-case words joined by dashes.
pub(super) fn export_slug(title: &str) -> String {
    let words: Vec<String> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    let slug: String = words.join("-").chars().take(48).collect();
    if slug.is_empty() { "chat".into() } else { slug }
}

/// "agent" or "agents" for `n`.
pub(super) fn agents_word(n: usize) -> &'static str {
    if n == 1 { "agent" } else { "agents" }
}

/// Where a turn runs and how its agent is set up, see `Workspace::launch_turn`.
pub(super) struct TurnTarget {
    pub(super) thread_id: ThreadId,
    /// The checkout the agent works in.
    pub(super) workdir: PathBuf,
    /// Model to ask for; `None` keeps the agent's own.
    pub(super) model: Option<String>,
    /// Session option values to apply once the session starts.
    pub(super) options: Vec<(String, String)>,
}

/// Whether `agent` can take part in a comparison right now: installed, and
/// signed in when its provider needs a Perihelion account.
pub(super) fn can_compare(agent: &AgentChoice) -> bool {
    agent.available && !agent.needs_account
}

/// The agents a new comparison starts with: the current one first, then
/// other installed agents of different providers, up to `limit`.
pub(super) fn default_compare_picks(
    agents: &[AgentChoice],
    current: usize,
    limit: usize,
    off: &[String],
) -> Vec<String> {
    let mut picks: Vec<&AgentChoice> = Vec::new();
    let ordered = agents.get(current).into_iter().chain(
        agents
            .iter()
            .enumerate()
            .filter(|(ix, _)| *ix != current)
            .map(|(_, a)| a),
    );
    for agent in ordered {
        if picks.len() >= limit {
            break;
        }
        if can_compare(agent)
            && !off.contains(&agent.provider)
            && !picks.iter().any(|p| p.provider == agent.provider)
        {
            picks.push(agent);
        }
    }
    picks.into_iter().map(|agent| agent.id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, provider: &str, available: bool) -> AgentChoice {
        AgentChoice {
            id: id.to_owned(),
            label: id.to_owned(),
            provider: provider.to_owned(),
            model: "default".to_owned(),
            launch: perihelion_acp::AgentLaunch::default(),
            available,
            offline: false,
            models: Vec::new(),
            options: Vec::new(),
            account: None,
            needs_account: false,
            enabled: true,
        }
    }

    #[test]
    fn the_clock_follows_the_machine_offset() {
        let hour = 3_600_000;
        assert!(counts_to_twelve("%I:%M:%S %p") && counts_to_twelve("%r"));
        assert!(!counts_to_twelve("%H:%M:%S") && !counts_to_twelve("%T"));
        assert_eq!(clock_at(0, 0), (0, 0));
        assert_eq!(clock_at(8 * hour + 7 * 60_000, 7 * hour), (15, 7));
        assert_eq!(clock_at(0, -hour), (23, 0));
        assert_eq!(clock_at(12 * hour, 0), (12, 0));
    }

    #[test]
    fn compare_picks_start_with_the_current_agent_and_skip_repeats() {
        let agents = vec![
            agent("claude", "claude", true),
            agent("codex", "codex", true),
            agent("claude-opus", "claude", true),
            agent("gemini", "gemini", false),
            agent("antigravity", "antigravity", true),
        ];
        assert_eq!(
            default_compare_picks(&agents, 1, 3, &[]),
            vec!["codex", "claude", "antigravity"]
        );
        assert_eq!(
            default_compare_picks(&agents, 0, 2, &[]),
            vec!["claude", "codex"]
        );
        // Only installed agents count; one is not enough to compare.
        let lonely = vec![agent("claude", "claude", true), agent("x", "x", false)];
        assert_eq!(default_compare_picks(&lonely, 0, 3, &[]), vec!["claude"]);
    }

    #[test]
    fn pr_badge_counts_passing_checks() {
        let check = |state: &str| perihelion_git::PrCheck {
            name: "ci".into(),
            state: state.into(),
            link: None,
        };
        assert_eq!(pr_badge(12, &[]), "PR #12");
        let checks = [check("SUCCESS"), check("SUCCESS"), check("FAILURE")];
        assert_eq!(pr_badge(12, &checks), "PR #12 (2/3)");
    }

    #[test]
    fn utc_offsets_parse_from_date_output() {
        assert_eq!(parse_utc_offset("+0700\n"), Some(25_200));
        assert_eq!(parse_utc_offset("-0530"), Some(-19_800));
        assert_eq!(parse_utc_offset("+0000"), Some(0));
        assert_eq!(parse_utc_offset("UTC"), None);
        assert_eq!(parse_utc_offset("+07"), None);
        assert_eq!(parse_utc_offset(""), None);
    }

    #[test]
    fn streaming_modes_reveal_text_differently() {
        let text = "First.\n\nSecond is still comi";
        assert_eq!(streamed_text(StreamingMode::Live, text), text);
        assert_eq!(streamed_text(StreamingMode::Paragraphs, text), "First.");
        assert_eq!(streamed_text(StreamingMode::Paragraphs, "one para"), "");
        assert_eq!(streamed_text(StreamingMode::OnFinish, text), "");
    }

    #[test]
    fn titles_come_from_the_first_line() {
        assert_eq!(
            title_from("Fix the flaky test\nmore detail"),
            "Fix the flaky test"
        );
        assert_eq!(title_from("   "), UNTITLED);
        let long = "a".repeat(60);
        assert_eq!(title_from(&long).chars().count(), 49);
    }

    #[test]
    fn ages_are_compact() {
        assert_eq!(age(0, 0), "now");
        assert_eq!(age(5 * 60_000, 0), "5m");
        assert_eq!(age(3 * 3_600_000, 0), "3h");
        assert_eq!(age(2 * 86_400_000, 0), "2d");
    }

    fn item(created_at: i64) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: ThreadId::generate(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: String::new(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at,
        }
    }

    #[test]
    fn trace_runs_fold_long_stretches_only() {
        let of = |kind| Item { kind, ..item(0) };
        use ItemKind::*;
        let items: Vec<Item> = [
            UserMessage,
            CommandExecution,
            CommandExecution,
            AssistantMessage,
            Reasoning,
            CommandExecution,
            ToolCall,
            CommandExecution,
            FileChange,
            CommandExecution,
            CommandExecution,
            CommandExecution,
        ]
        .into_iter()
        .map(of)
        .collect();
        assert_eq!(trace_runs(&items, 3), vec![4..8, 9..12]);
        assert_eq!(
            trace_summary(&items[4..8]),
            "Ran 2 commands, used 1 tool, thought once"
        );
        assert_eq!(trace_summary(&items[9..12]), "Ran 3 commands");
        assert!(trace_runs(&[], 3).is_empty());
        let mut failed = items[9..12].to_vec();
        failed[1].status = ItemStatus::Failed;
        assert_eq!(trace_failures(&failed), 1);
    }

    #[test]
    fn memories_used_reads_detail_and_tolerates_bad_json() {
        let mut message = item(1);
        assert!(memories_used(&message).is_empty());

        let id = MemoryId::generate();
        message.detail = Some(serde_json::json!({
            "memories_used": [{
                "id": id,
                "text": "use tabs",
                "anchor_path": "src/lib.rs",
                "stale": true
            }]
        }));
        let used = memories_used(&message);
        assert_eq!(used.len(), 1);
        assert_eq!(used[0].id, id);
        assert_eq!(used[0].anchor_path.as_deref(), Some("src/lib.rs"));
        assert!(used[0].stale);

        message.detail = Some(serde_json::json!({ "memories_used": "nope" }));
        assert!(memories_used(&message).is_empty());
        message.detail = Some(serde_json::json!({ "other": 1 }));
        assert!(memories_used(&message).is_empty());
    }

    #[test]
    fn upsert_replaces_by_id_and_keeps_reading_order() {
        let (first, mut second, third) = (item(10), item(20), item(30));
        let mut items = vec![first.clone(), third.clone()];

        // An item first seen late lands where its creation time puts it.
        upsert(&mut items, second.clone());
        let ids: Vec<_> = items.iter().map(|item| item.id.clone()).collect();
        assert_eq!(ids, [first.id.clone(), second.id.clone(), third.id.clone()]);

        second.text = "updated".into();
        upsert(&mut items, second.clone());
        assert_eq!(items.len(), 3);
        assert_eq!(items[1].text, "updated");

        let last = item(30);
        upsert(&mut items, last.clone());
        assert_eq!(items[3].id, last.id, "ties keep arrival order");
    }

    #[test]
    fn short_paths_keep_the_last_two_parts() {
        let path = std::path::Path::new("/data/worktrees/demo/new-chat-1");
        assert_eq!(short_path(path), "demo/new-chat-1");
    }

    fn permission_options() -> Vec<PermissionOption> {
        let option = |id: &str, kind| PermissionOption {
            id: id.into(),
            label: id.into(),
            kind,
        };
        vec![
            option("no", PermissionKind::RejectOnce),
            option("yes", PermissionKind::AllowOnce),
        ]
    }

    #[test]
    fn rules_pick_one_time_options_only() {
        let options = permission_options();
        assert_eq!(
            rule_decision(RuleAction::Allow, &options),
            Some(PermissionDecision::Selected("yes".into()))
        );
        assert_eq!(
            rule_decision(RuleAction::Deny, &options),
            Some(PermissionDecision::Selected("no".into()))
        );
        let always = vec![PermissionOption {
            id: "always".into(),
            label: "Always".into(),
            kind: PermissionKind::AllowAlways,
        }];
        assert_eq!(rule_decision(RuleAction::Allow, &always), None);
        assert_eq!(
            rule_decision(RuleAction::Deny, &always),
            Some(PermissionDecision::Cancelled)
        );
    }

    #[test]
    fn plan_prefix_is_added_once() {
        let once = with_plan_prefix("fix it", InteractionMode::Plan);
        assert!(once.starts_with(PLAN_PREFIX));
        assert_eq!(with_plan_prefix(&once, InteractionMode::Plan), once);
        assert_eq!(
            with_plan_prefix("fix it", InteractionMode::Default),
            "fix it"
        );
        assert_eq!(title_from(&once), "fix it");
    }

    #[test]
    fn hidden_characters_do_not_hide_a_command_from_others() {
        for lead in [
            "",
            " \n",
            "\u{feff}",
            "\u{200b}\u{2060}",
            " \u{ad}\u{202e}",
            "\u{3164}",
        ] {
            for command in ["/deploy", "$deploy"] {
                let text = format!("{lead}{command}");
                let sent = as_plain_message(false, text.clone());
                assert!(sent.starts_with("Message from another agent:"), "{text:?}");
                assert_eq!(as_plain_message(true, text.clone()), text);
            }
        }
        for text in ["run /deploy", "\u{200b}hello"] {
            assert_eq!(as_plain_message(false, text.into()), text);
        }
    }

    #[test]
    fn slash_exact_needs_the_whole_command() {
        assert_eq!(slash_exact("/review"), Some(SlashCommand::Review));
        assert_eq!(slash_exact(" /New "), Some(SlashCommand::New));
        assert_eq!(slash_exact("/re"), None);
        assert_eq!(slash_exact("/review please"), None);
        for command in SlashCommand::ALL {
            assert_eq!(slash_exact(command.name()), Some(command));
        }
    }

    #[test]
    fn model_search_matches_every_word_in_any_field() {
        let fields = ["OpenCode/Hy4 flash Free", "opencode/hy4-flash-free"];
        assert!(matches_search("", &fields));
        assert!(matches_search("hy4 free", &fields));
        assert!(matches_search("flash-free", &fields));
        assert!(!matches_search("gemini", &fields));
        assert!(!matches_search("hy4 pro", &fields));
    }

    #[test]
    fn active_model_falls_back_to_the_runtime_model() {
        let choice = agent("opencode", "opencode", true);
        let config = SessionConfig {
            config_options: vec![ConfigOption {
                id: "model".into(),
                name: "Model".into(),
                category: Some("model".into()),
                current_value: "opencode/big-pickle".into(),
                options: Vec::new(),
            }],
            ..SessionConfig::default()
        };
        assert_eq!(
            resolve_active_model(None, Some(&choice), Some(&config)).as_deref(),
            Some("opencode/big-pickle")
        );
        assert_eq!(
            resolve_active_model(None, Some(&choice), None).as_deref(),
            Some("default")
        );
        let picked = "google/gemini-4-neon".to_string();
        assert_eq!(
            resolve_active_model(Some(&picked), Some(&choice), Some(&config)).as_deref(),
            Some("google/gemini-4-neon")
        );
    }

    #[test]
    fn the_picker_follows_hidden_models_and_their_order() {
        let list = |ids: &[&str]| -> Vec<(String, String)> {
            ids.iter().map(|id| ((*id).into(), (*id).into())).collect()
        };
        let own = perihelion_engine::InstanceSettings {
            hidden_models: vec!["b".into(), "c".into()],
            model_order: vec!["d".into(), "a".into()],
            ..Default::default()
        };
        let all = list(&["a", "b", "c", "d", "e"]);
        assert_eq!(
            picker_models(all.clone(), Some(&own), |id| id == "c"),
            list(&["d", "a", "c", "e"])
        );
        assert_eq!(picker_models(all.clone(), None, |_| false), all);
    }

    #[test]
    fn favorite_models_are_keyed_by_provider_and_sorted_first() {
        assert_eq!(favorite_key("claude", "opus"), "claude/opus");
        let models = vec![
            ("sonnet".to_string(), "Sonnet".to_string()),
            ("opus".to_string(), "Opus".to_string()),
            ("haiku".to_string(), "Haiku".to_string()),
        ];
        let favorites = vec!["claude/opus".to_string(), "codex/haiku".to_string()];
        let arranged = arrange_models(models, &favorites, "claude");
        let ids: Vec<&str> = arranged.iter().map(|(id, _, _)| id.as_str()).collect();
        assert_eq!(ids, ["opus", "sonnet", "haiku"]);
        assert_eq!(
            arranged.iter().map(|(_, _, fav)| *fav).collect::<Vec<_>>(),
            [true, false, false]
        );
    }

    #[test]
    fn attachments_prefix_the_prompt_without_spoiling_the_title() {
        let files = vec!["src/lib.rs".to_string(), "README.md".to_string()];
        let prompt = with_attachments("explain these", &files);
        assert_eq!(prompt, "@src/lib.rs @README.md\n\nexplain these");
        assert_eq!(with_attachments("hi", &[]), "hi");
        assert_eq!(title_from(&prompt), "explain these");
        assert_eq!(
            title_from(&with_plan_prefix(&prompt, InteractionMode::Plan)),
            "explain these"
        );
        // A real first line that merely starts with a mention stays.
        assert_eq!(title_from("@bob fix this"), "@bob fix this");
        assert_eq!(title_from("@a @b"), "@a @b");

        // Files and a comment, but no words: the comment names the chat.
        let comment =
            crate::review_comment::ReviewComment::on_file("a.rs", "one", 1, 1, "Rename").unwrap();
        let sent = crate::review_comment::with_comments("@a.png".into(), &[comment]);
        assert_eq!(title_from(&sent), "Rename");
    }

    #[test]
    fn paths_with_spaces_are_quoted_in_mentions() {
        assert_eq!(mention_ref("src/lib.rs"), "@src/lib.rs");
        assert_eq!(mention_ref("my docs/a b.md"), "@\"my docs/a b.md\"");
        let files = vec!["my docs/a b.md".to_string(), "README.md".to_string()];
        let prompt = with_attachments("explain these", &files);
        assert_eq!(prompt, "@\"my docs/a b.md\" @README.md\n\nexplain these");
        assert_eq!(title_from(&prompt), "explain these");
        assert!(!only_mentions("@\"unclosed path"));
        assert!(!only_mentions("@\"\""));
    }

    #[test]
    fn attachments_are_named_relative_to_the_checkout() {
        let workdir = std::path::Path::new("/work/demo");
        assert_eq!(
            attachment_label(std::path::Path::new("/work/demo/src/lib.rs"), workdir),
            "src/lib.rs"
        );
        assert_eq!(
            attachment_label(std::path::Path::new("/elsewhere/a.txt"), workdir),
            "/elsewhere/a.txt"
        );
    }

    #[test]
    fn projects_sort_by_the_preference() {
        let key = |name: &str, created_at, last_used| ProjectKey {
            name: name.into(),
            created_at,
            last_used,
            meta: Default::default(),
        };
        let mut keys = [key("beta", 1, 50), key("alpha", 3, 10), key("gamma", 2, 90)];
        assert_eq!(project_order(&keys, ProjectOrder::Oldest), [0, 2, 1]);
        assert_eq!(project_order(&keys, ProjectOrder::Name), [1, 0, 2]);
        assert_eq!(project_order(&keys, ProjectOrder::Recent), [2, 0, 1]);
        keys[2].meta.archived = true;
        keys[1].meta.pinned = true;
        assert_eq!(project_order(&keys, ProjectOrder::Oldest), [1, 0, 2]);
    }

    #[test]
    fn diff_layout_maps_to_a_viewer_mode() {
        assert!(matches!(
            diff_mode_for(DiffLayout::Unified),
            DiffMode::Unified
        ));
        assert!(matches!(diff_mode_for(DiffLayout::Split), DiffMode::Split));
    }

    #[test]
    fn thread_cost_sums_one_currency_only() {
        let session = |micros: Option<i64>, currency: Option<&str>| ProviderSession {
            id: perihelion_core::ProviderSessionId::generate(),
            thread_id: ThreadId::generate(),
            account_id: None,
            provider: "claude".into(),
            model: "default".into(),
            native_session_id: None,
            last_completed_run_ordinal: 0,
            context_window: None,
            used_tokens: None,
            created_at: 0,
            cost_micros: micros,
            native_cost_micros: None,
            cost_currency: currency.map(str::to_owned),
        };
        assert_eq!(thread_cost(&[session(None, None)]), None);
        assert_eq!(
            thread_cost(&[
                session(Some(100_000), Some("USD")),
                session(None, None),
                session(Some(50_000), Some("USD")),
            ]),
            Some((150_000, "USD".to_owned()))
        );
        assert_eq!(
            thread_cost(&[session(Some(1), Some("USD")), session(Some(1), Some("EUR"))]),
            None
        );
        assert_eq!(format_cost(420_000, "USD"), "$0.42");
        assert_eq!(format_cost(3_000, "USD"), "<$0.01");
        assert_eq!(format_cost(0, "USD"), "$0.00");
        assert_eq!(format_cost(1_200_000, "JPY"), "1.20 JPY");
    }

    #[test]
    fn terminal_excerpts_fence_safely() {
        assert_eq!(
            terminal_excerpt("$ cargo test\nok", "Shell 1"),
            "Output from the terminal (Shell 1):\n\n```\n$ cargo test\nok\n```\n"
        );
        let tricky = terminal_excerpt("before\n````\nafter", "dev");
        assert!(tricky.contains("\n`````\nbefore"));
        assert!(tricky.ends_with("after\n`````\n"));
    }

    #[test]
    fn token_counts_are_compact() {
        assert_eq!(compact(940), "940");
        assert_eq!(compact(6_800), "6.8k");
    }

    #[test]
    fn recordings_travel_inline_up_to_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let big = vec![0u8; (MAX_AUDIO_BYTES / 2 + 1) as usize];
        std::fs::write(dir.path().join("a.wav"), &big).unwrap();
        std::fs::write(dir.path().join("b.WAV"), &big).unwrap();
        std::fs::write(dir.path().join("c.m4a"), b"m").unwrap();
        std::fs::create_dir(dir.path().join("d.wav")).unwrap();
        let files = ["a.wav", "b.WAV", "c.m4a", "d.wav"].map(str::to_owned);
        let (inline, others) = split_images(&files, dir.path());
        assert_eq!(inline, [dir.path().join("a.wav")]);
        assert_eq!(others, ["b.WAV", "c.m4a", "d.wav"]);
        assert!(matches!(
            &encode_images(&inline)[..],
            [PromptBlock::Audio { mime_type, .. }] if mime_type == "audio/wav"
        ));
    }

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        for (input, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(input.as_bytes()), want);
        }
        assert_eq!(base64_encode(&[0xff, 0xfe, 0xfd]), "//79");
    }

    #[test]
    fn export_keeps_conversation_and_drops_reasoning() {
        let mut user = item(1);
        user.kind = ItemKind::UserMessage;
        user.text = "fix [assistant-quote-1]\n\n<assistant_citations>\nRead.\n[{\"id\":\"assistant-quote-1\",\"citation\":{\"version\":1,\"threadId\":\"t\",\"messageId\":\"m\",\"text\":\"it\"}}]\n</assistant_citations>".replace("Read.", perihelion_core::CITATIONS_PLAIN);
        let mut thinking = item(2);
        thinking.kind = ItemKind::Reasoning;
        thinking.text = "secret chain".into();
        let mut command = item(3);
        command.kind = ItemKind::CommandExecution;
        command.text = "cargo test".into();
        let mut reply = item(4);
        reply.kind = ItemKind::AssistantMessage;
        reply.text = "Done.".into();
        let md = export_thread_markdown("Fix bug", &[user, thinking, command, reply]);
        assert_eq!(
            md,
            "# Fix bug\n\n## User\n\nfix it\n\n## Command\n\n```\ncargo test\n```\n\n## Assistant\n\nDone.\n"
        );
        assert_eq!(export_thread_markdown("Empty", &[]), "# Empty\n");
    }

    #[test]
    fn export_keeps_a_pages_words_as_plain_text() {
        let mut page = item(1);
        page.text = "Visual: Chart\n```\n[click](https://example.com)".into();
        page.detail = Some(serde_json::json!({"html_render": {"title": "Chart", "height": 200}}));
        assert_eq!(
            export_thread_markdown("Pages", &[page]),
            "# Pages\n\n## Assistant\n\n````text\nVisual: Chart\n```\n\
             [click](https://example.com)\n````\n"
        );
    }

    #[test]
    fn export_slug_is_a_safe_file_name() {
        assert_eq!(export_slug("Fix: the /login bug!"), "fix-the-login-bug");
        assert_eq!(export_slug("***"), "chat");
        assert!(export_slug(&"a".repeat(100)).len() <= 48);
    }

    #[test]
    fn model_names_resolve_by_id_label_or_unique_part() {
        let choices = vec![
            ("sonnet-5".to_string(), "Sonnet 5".to_string()),
            ("opus-5".to_string(), "Opus 5".to_string()),
            ("opus-5-fast".to_string(), "Opus 5 Fast".to_string()),
        ];
        assert_eq!(pick_by_name(&choices, "OPUS 5").as_deref(), Some("opus-5"));
        assert_eq!(pick_by_name(&choices, "son").as_deref(), Some("sonnet-5"));
        assert_eq!(pick_by_name(&choices, "opus"), None);
        assert_eq!(pick_by_name(&choices, "haiku"), None);
    }

    #[test]
    fn slash_arguments_only_reach_commands_that_take_them() {
        assert_eq!(
            slash_parse("/model  sonnet 5 "),
            Some((SlashCommand::Model, "sonnet 5".to_string()))
        );
        assert_eq!(
            slash_parse("/agent"),
            Some((SlashCommand::Agent, String::new()))
        );
        assert_eq!(
            slash_parse("/clear"),
            Some((SlashCommand::Clear, "".into()))
        );
        assert_eq!(slash_parse("/clear now"), None);
        assert_eq!(
            slash_parse("/remember  use tabs in src/lib.rs "),
            Some((SlashCommand::Remember, "use tabs in src/lib.rs".to_string()))
        );
        assert_eq!(
            slash_parse("/remember"),
            Some((SlashCommand::Remember, String::new()))
        );
        assert_eq!(
            slash_parse("/btw  what is it changing right now? "),
            Some((
                SlashCommand::Btw,
                "what is it changing right now?".to_string()
            ))
        );
        assert_eq!(
            slash_parse("/btw"),
            Some((SlashCommand::Btw, String::new()))
        );
        assert_eq!(
            slash_parse("/side why"),
            Some((SlashCommand::Btw, "why".to_string()))
        );
        assert_eq!(
            slash_parse("/plan  fix the login bug "),
            Some((SlashCommand::Plan, "fix the login bug".to_string()))
        );
        assert_eq!(
            slash_parse("/default"),
            Some((SlashCommand::Default, String::new()))
        );
        assert_eq!(slash_parse("/nope"), None);
        assert_eq!(slash_parse("hello /model"), None);
    }

    #[test]
    fn only_small_known_images_go_inline() {
        let dir = std::env::temp_dir().join(format!("perihelion-img-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.PNG"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let files = vec!["a.PNG".to_string(), "notes.txt".into(), "gone.png".into()];
        let (images, others) = split_images(&files, &dir);
        assert_eq!(images, [dir.join("a.PNG")]);
        assert_eq!(others, ["notes.txt", "gone.png"]);
        let blocks = encode_images(&images);
        assert!(matches!(
            blocks.as_slice(),
            [PromptBlock::Image { mime_type, data_base64 }]
                if mime_type == "image/png" && data_base64 == "eA=="
        ));
        assert_eq!(
            image_mime(std::path::Path::new("x.jpeg")),
            Some("image/jpeg")
        );
        assert_eq!(image_mime(std::path::Path::new("x.svg")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The ids and categories the Codex, Claude, Fx and Kiro adapters report.
    #[test]
    fn speed_reasoning_and_backend_options_are_offered_in_t3_words() {
        for (id, category) in [
            ("reasoning_effort", Some("thought_level")),
            ("fast-mode", Some("speed")),
            ("fast", Some("speed")),
            ("ultracode", Some("model_config")),
            ("effortLevel", None),
            ("provider", None),
            ("ultrafast", None),
        ] {
            assert!(is_tuning_option(id, category), "{id}");
        }
        assert!(!is_tuning_option("mode", Some("mode")));
        assert!(!is_tuning_option("model", Some("model")));

        let spec = |id: &str| {
            in_t3_words(OptionSpec {
                id: id.into(),
                label: "Reasoning effort".into(),
                current: "xhigh".into(),
                values: vec![
                    ("xhigh".into(), "Xhigh".into()),
                    ("persistent".into(), "Persistent".into()),
                ],
            })
        };
        let codex = spec("reasoning_effort");
        assert_eq!(codex.label, "Reasoning");
        assert_eq!(codex.values[0].1, "Extra High");
        assert_eq!(codex.values[1].1, "Persistent");
        assert_eq!(spec("agent").label, "Reasoning effort");
    }
}
