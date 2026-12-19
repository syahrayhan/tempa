//! Pure helpers: text, time, slash commands, ordering. Unit tests live here.

use super::*;

/// `PR #12`, or `PR #12 (3/3)` once CI checks are known.
pub(super) fn pr_badge(number: u64, checks: &[tempa_git::PrCheck]) -> String {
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

/// The option id to pick for a permission request the runtime mode answers on
/// its own, or `None` when the user must decide.
///
/// Only selects `AllowOnce` so a temporary runtime mode never grants a lasting
/// `AllowAlways` inside the agent, and never falls back to an unknown option.
/// `AutoAcceptEdits` only approves verified `ToolKind::Edit` calls, never by
/// substring-matching untrusted title text.
pub(super) fn auto_permission(
    mode: RuntimeMode,
    tool_kind: Option<ToolKind>,
    options: &[PermissionOption],
) -> Option<String> {
    let approve = match mode {
        RuntimeMode::ApprovalRequired => false,
        RuntimeMode::Auto | RuntimeMode::FullAccess => true,
        RuntimeMode::AutoAcceptEdits => tool_kind == Some(ToolKind::Edit),
    };
    if !approve {
        return None;
    }
    options
        .iter()
        .find(|option| option.kind == PermissionKind::AllowOnce)
        .map(|option| option.id.clone())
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

/// The agent's session mode that best matches the two selectors, if it has one.
/// shortcut: matches mode ids and names by keyword, since ACP defines no standard ids.
pub(super) fn acp_mode_for(
    runtime: RuntimeMode,
    interaction: InteractionMode,
    config: &SessionConfig,
) -> Option<String> {
    let find = |words: &[&str]| {
        config
            .available_modes
            .iter()
            .find(|mode| {
                let id = mode.id.to_lowercase();
                let name = mode.name.to_lowercase();
                words
                    .iter()
                    .any(|word| id.contains(word) || name.contains(word))
            })
            .map(|mode| mode.id.clone())
    };
    if interaction == InteractionMode::Plan
        && let Some(mode) = find(&["plan"])
    {
        return Some(mode);
    }
    match runtime {
        RuntimeMode::FullAccess => find(&["bypass", "full", "yolo"]),
        RuntimeMode::AutoAcceptEdits => find(&["accept", "edit"]),
        RuntimeMode::Auto => find(&["auto"]),
        RuntimeMode::ApprovalRequired => find(&["default", "ask", "approval"]),
    }
}

/// A quiet one-line trace row: a verb, an optional monospace subject, and an
/// optional expanded body.
pub(super) fn trace_row(
    id: SharedString,
    verb: SharedString,
    subject: Option<SharedString>,
    body: Option<SharedString>,
    failed: bool,
    palette: &Palette,
    cx: &App,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let mono = cx.theme().mono_font_family.clone();
    v_flex()
        .id(id)
        .gap_1p5()
        .cursor_pointer()
        .child(
            h_flex()
                .gap_1p5()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(
                    div()
                        .flex_none()
                        .text_color(if failed {
                            palette.removed
                        } else {
                            palette.text_secondary
                        })
                        .child(verb),
                )
                .when_some(subject, |this, subject| {
                    this.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(mono.clone())
                            .child(subject),
                    )
                }),
        )
        .when_some(body, |this, body| {
            this.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .bg(palette.inset)
                    .text_xs()
                    .font_family(mono)
                    .text_color(palette.text_secondary)
                    .child(body),
            )
        })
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
pub(super) fn trace_runs(items: &[Item], min: usize) -> Vec<std::ops::Range<usize>> {
    let mut runs = Vec::new();
    let mut start = None;
    for ix in 0..=items.len() {
        match (items.get(ix).is_some_and(|item| is_trace(item.kind)), start) {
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
pub(super) fn trace_summary(items: &[Item]) -> String {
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
pub(super) fn trace_failures(items: &[Item]) -> usize {
    items
        .iter()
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
    let text = without_attachment_line(text);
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

/// Whether `line` is made only of `@path` / `@"path with space"` references.
pub(super) fn only_mentions(line: &str) -> bool {
    let mut rest = line.trim();
    if rest.is_empty() {
        return false;
    }
    while !rest.is_empty() {
        let Some(after) = rest.strip_prefix('@') else {
            return false;
        };
        let (name, tail) = match after.strip_prefix('"') {
            Some(quoted) => match quoted.split_once('"') {
                Some(split) => split,
                None => return false,
            },
            None => after.split_once(char::is_whitespace).unwrap_or((after, "")),
        };
        if name.is_empty() {
            return false;
        }
        rest = tail.trim_start();
    }
    true
}

/// The part of a streaming assistant message that `mode` shows.
pub(super) fn streamed_text(mode: StreamingMode, text: &str) -> &str {
    match mode {
        StreamingMode::Live => text,
        StreamingMode::Paragraphs => text.rfind("\n\n").map_or("", |end| &text[..end]),
        StreamingMode::OnFinish => "",
    }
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
pub(super) fn favorite_key(provider: &str, model_id: &str) -> String {
    format!("{provider}/{model_id}")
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
}

impl SlashCommand {
    pub(super) const ALL: [SlashCommand; 28] = [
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
            SlashCommand::Fork => "Fork the current thread",
            SlashCommand::Push => "Push the current branch",
            SlashCommand::New => "Start a new chat",
            SlashCommand::Delegate => "Delegate a task to a subagent thread",
            SlashCommand::Compare => "Send one task to several agents and compare the results",
            SlashCommand::Clear => "Clear the composer and attachments",
            SlashCommand::Rename => "Rename the open thread",
            SlashCommand::Export => "Export the thread as Markdown to Downloads",
            SlashCommand::Model => "List models, or switch with /model <name>",
            SlashCommand::Agent => "List agents, or switch with /agent <name>",
            SlashCommand::Goal => {
                "Work until the project check passes: /goal <task>, or /goal to stop"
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
                "Continue the turn that stopped when Tempa closed, with the same agent"
            }
        }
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

/// The commands `text` could still become: one line, starting with `/`, no
/// space yet.
pub(super) fn slash_matches(text: &str) -> Vec<SlashCommand> {
    let typed = text.trim().to_lowercase();
    if !typed.starts_with('/') || typed.contains(char::is_whitespace) {
        return Vec::new();
    }
    SlashCommand::ALL
        .into_iter()
        .filter(|command| command.name().starts_with(&typed))
        .collect()
}

/// The command `text` spells out in full.
pub(super) fn slash_exact(text: &str) -> Option<SlashCommand> {
    let typed = text.trim().to_lowercase();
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
pub(super) fn memories_used(item: &Item) -> Vec<tempa_engine::UsedMemory> {
    item.detail
        .as_ref()
        .and_then(|detail| detail.get("memories_used"))
        .and_then(|used| serde_json::from_value(used.clone()).ok())
        .unwrap_or_default()
}

pub(super) const DAY_MS: i64 = 86_400_000;

/// Age bucket of the "Recent" sidebar view.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TimeBucket {
    Today,
    Yesterday,
    Last7Days,
    Older,
}

impl TimeBucket {
    pub(super) const ALL: [TimeBucket; 4] =
        [Self::Today, Self::Yesterday, Self::Last7Days, Self::Older];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Yesterday => "Yesterday",
            Self::Last7Days => "Last 7 days",
            Self::Older => "Older",
        }
    }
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

/// The machine's UTC offset in milliseconds, read once. Falls back to UTC.
pub(super) fn local_offset_ms() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        std::process::Command::new("date")
            .arg("+%z")
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| parse_utc_offset(&String::from_utf8_lossy(&out.stdout)))
            .map_or(0, |seconds| seconds * 1000)
    })
}

/// The bucket of a thread last updated at `then`, by local calendar days.
/// shortcut: the offset is read once at first use, so a DST change needs a restart.
pub(super) fn time_bucket(now: i64, then: i64) -> TimeBucket {
    time_bucket_at(now, then, local_offset_ms())
}

/// [`time_bucket`] for a fixed UTC offset in milliseconds.
pub(super) fn time_bucket_at(now: i64, then: i64, offset_ms: i64) -> TimeBucket {
    let (now, then) = (now + offset_ms, then + offset_ms);
    match now.div_euclid(DAY_MS) - then.div_euclid(DAY_MS) {
        ..=0 => TimeBucket::Today,
        1 => TimeBucket::Yesterday,
        2..=7 => TimeBucket::Last7Days,
        _ => TimeBucket::Older,
    }
}

/// Group of the "Status" sidebar view.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum StatusGroup {
    NeedsAttention,
    Working,
    Idle,
}

impl StatusGroup {
    pub(super) const ALL: [StatusGroup; 3] = [Self::NeedsAttention, Self::Working, Self::Idle];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::NeedsAttention => "Needs Attention",
            Self::Working => "Working",
            Self::Idle => "Idle",
        }
    }
}

pub(super) fn status_group(status: ThreadStatus) -> StatusGroup {
    match status {
        ThreadStatus::NeedsApproval | ThreadStatus::Failed => StatusGroup::NeedsAttention,
        ThreadStatus::Running => StatusGroup::Working,
        _ => StatusGroup::Idle,
    }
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
pub(super) fn age(now: i64, then: i64) -> String {
    let minutes = (now - then).max(0) / 60_000;
    match minutes {
        0 => "now".to_string(),
        1..=59 => format!("{minutes}m"),
        60..=1439 => format!("{}h", minutes / 60),
        _ => format!("{}d", minutes / 1440),
    }
}

/// The last two components of `path`, enough to tell worktrees apart.
pub(super) fn short_path(path: &std::path::Path) -> String {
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
pub(super) fn tempa_engine_token_cap() -> u64 {
    tempa_handoff::token_cap_from_env() as u64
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

/// Sends a prompt, as text alone or text followed by `images` when the agent
/// advertised `promptCapabilities.image`.
pub(super) fn send_prompt(
    connection: &AgentConnection,
    session_id: &str,
    text: &str,
    images: &[PromptBlock],
) -> tempa_acp::Result<()> {
    if images.is_empty() || !connection.supports_images() {
        return connection.prompt(session_id, text);
    }
    let mut blocks = vec![PromptBlock::Text(text.to_string())];
    blocks.extend(images.iter().cloned());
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

/// How often to fetch origin: `secs` as set, limited by the power profile.
/// Zero means never.
pub(super) fn effective_auto_fetch_secs(secs: u32, profile: PowerProfile) -> u64 {
    let secs = u64::from(secs);
    match profile {
        PowerProfile::BatterySaver => 0,
        PowerProfile::Balanced if secs > 0 => secs.max(60),
        PowerProfile::Balanced | PowerProfile::Performance => secs,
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

/// Splits attached files into images small enough to send inline (as absolute
/// paths) and everything else, which stays an `@path` reference.
pub(super) fn split_images(
    files: &[String],
    workdir: &std::path::Path,
) -> (Vec<PathBuf>, Vec<String>) {
    let mut images = Vec::new();
    let mut others = Vec::new();
    for file in files {
        let path = workdir.join(file);
        let small = std::fs::metadata(&path).is_ok_and(|meta| meta.len() <= MAX_IMAGE_BYTES);
        if image_mime(&path).is_some() && small {
            images.push(path);
        } else {
            others.push(file.clone());
        }
    }
    (images, others)
}

/// Reads and encodes `paths` as image prompt blocks. Unreadable files are
/// logged and skipped.
pub(super) fn encode_images(paths: &[PathBuf]) -> Vec<PromptBlock> {
    paths
        .iter()
        .filter_map(|path| {
            let mime = image_mime(path)?;
            match std::fs::read(path) {
                Ok(bytes) => Some(PromptBlock::Image {
                    mime_type: mime.to_string(),
                    data_base64: base64_encode(&bytes),
                }),
                Err(error) => {
                    log::warn!("couldn't read image {}: {error}", path.display());
                    None
                }
            }
        })
        .collect()
}

/// Standard base64 (RFC 4648, padded).
pub(super) fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, byte)| {
            acc | u32::from(*byte) << (16 - 8 * i)
        });
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A thread as Markdown: a title, then each message and tool step.
pub(super) fn export_thread_markdown(title: &str, items: &[Item]) -> String {
    let mut out = format!("# {title}\n");
    for item in items {
        let text = item.text.trim();
        let (heading, body) = match item.kind {
            ItemKind::UserMessage => ("User", text.to_string()),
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
/// signed in when its provider needs a Tempa account.
pub(super) fn can_compare(agent: &AgentChoice) -> bool {
    agent.available && !agent.needs_account
}

/// The agents a new comparison starts with: the current one first, then
/// other installed agents of different providers, up to `limit`.
pub(super) fn default_compare_picks(
    agents: &[AgentChoice],
    current: usize,
    limit: usize,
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
        if can_compare(agent) && !picks.iter().any(|p| p.provider == agent.provider) {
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
            launch: tempa_acp::AgentLaunch::default(),
            available,
            offline: false,
            models: Vec::new(),
            options: Vec::new(),
            account: None,
            needs_account: false,
        }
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
            default_compare_picks(&agents, 1, 3),
            vec!["codex", "claude", "antigravity"]
        );
        assert_eq!(
            default_compare_picks(&agents, 0, 2),
            vec!["claude", "codex"]
        );
        // Only installed agents count; one is not enough to compare.
        let lonely = vec![agent("claude", "claude", true), agent("x", "x", false)];
        assert_eq!(default_compare_picks(&lonely, 0, 3), vec!["claude"]);
    }

    #[test]
    fn pr_badge_counts_passing_checks() {
        let check = |state: &str| tempa_git::PrCheck {
            name: "ci".into(),
            state: state.into(),
            link: None,
        };
        assert_eq!(pr_badge(12, &[]), "PR #12");
        let checks = [check("SUCCESS"), check("SUCCESS"), check("FAILURE")];
        assert_eq!(pr_badge(12, &checks), "PR #12 (2/3)");
    }

    #[test]
    fn starter_prompts_are_unique_and_non_empty() {
        let mut seen = HashSet::new();
        for (_, prompt) in &STARTER_PROMPTS {
            assert!(!prompt.is_empty() && seen.insert(*prompt));
        }
    }

    #[test]
    fn threads_fall_into_time_buckets() {
        let now = 100 * DAY_MS + 5_000;
        let at = |then| time_bucket_at(now, then, 0);
        assert_eq!(at(now), TimeBucket::Today);
        assert_eq!(at(100 * DAY_MS), TimeBucket::Today);
        assert_eq!(at(99 * DAY_MS + 1), TimeBucket::Yesterday);
        assert_eq!(at(98 * DAY_MS), TimeBucket::Last7Days);
        assert_eq!(at(93 * DAY_MS), TimeBucket::Last7Days);
        assert_eq!(at(92 * DAY_MS), TimeBucket::Older);
        assert_eq!(at(0), TimeBucket::Older);
    }

    #[test]
    fn buckets_follow_the_local_day() {
        let hour = 3_600_000;
        // 23:00 UTC is already the next day at +02:00.
        let then = 100 * DAY_MS + 23 * hour;
        let now = 101 * DAY_MS + hour;
        assert_eq!(time_bucket_at(now, then, 0), TimeBucket::Yesterday);
        assert_eq!(time_bucket_at(now, then, 2 * hour), TimeBucket::Today);
        // In the west both stamps fall on the earlier local day.
        assert_eq!(time_bucket_at(now, then, -2 * hour), TimeBucket::Today);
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
    fn statuses_map_to_sidebar_groups() {
        assert_eq!(
            status_group(ThreadStatus::NeedsApproval),
            StatusGroup::NeedsAttention
        );
        assert_eq!(
            status_group(ThreadStatus::Failed),
            StatusGroup::NeedsAttention
        );
        assert_eq!(status_group(ThreadStatus::Running), StatusGroup::Working);
        assert_eq!(status_group(ThreadStatus::Idle), StatusGroup::Idle);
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
    fn runtime_mode_decides_which_permissions_answer_themselves() {
        let options = permission_options();
        assert_eq!(
            auto_permission(
                RuntimeMode::ApprovalRequired,
                Some(ToolKind::Edit),
                &options
            ),
            None
        );
        assert_eq!(
            auto_permission(RuntimeMode::FullAccess, Some(ToolKind::Execute), &options).as_deref(),
            Some("yes")
        );
        assert_eq!(
            auto_permission(RuntimeMode::Auto, Some(ToolKind::Execute), &options).as_deref(),
            Some("yes")
        );
        assert_eq!(
            auto_permission(RuntimeMode::AutoAcceptEdits, Some(ToolKind::Edit), &options)
                .as_deref(),
            Some("yes")
        );
        assert_eq!(
            auto_permission(
                RuntimeMode::AutoAcceptEdits,
                Some(ToolKind::Execute),
                &options
            ),
            None
        );
        assert_eq!(
            auto_permission(RuntimeMode::AutoAcceptEdits, None, &options),
            None
        );
        // Never auto-selects reject or AllowAlways when AllowOnce is absent.
        assert_eq!(
            auto_permission(RuntimeMode::FullAccess, Some(ToolKind::Edit), &options[..1]),
            None
        );
        assert_eq!(
            auto_permission(RuntimeMode::FullAccess, Some(ToolKind::Edit), &[]),
            None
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
    fn modes_map_to_agent_modes_by_keyword() {
        use tempa_acp::ModeOption;
        let mode = |id: &str| ModeOption {
            id: id.into(),
            name: id.into(),
            description: None,
        };
        let config = SessionConfig {
            available_modes: vec![
                mode("default"),
                mode("acceptEdits"),
                mode("plan"),
                mode("bypassPermissions"),
            ],
            ..SessionConfig::default()
        };
        let pick = |runtime, interaction| acp_mode_for(runtime, interaction, &config);
        assert_eq!(
            pick(RuntimeMode::FullAccess, InteractionMode::Default).as_deref(),
            Some("bypassPermissions")
        );
        assert_eq!(
            pick(RuntimeMode::AutoAcceptEdits, InteractionMode::Default).as_deref(),
            Some("acceptEdits")
        );
        assert_eq!(
            pick(RuntimeMode::FullAccess, InteractionMode::Plan).as_deref(),
            Some("plan")
        );
        assert_eq!(
            pick(RuntimeMode::ApprovalRequired, InteractionMode::Default).as_deref(),
            Some("default")
        );
        assert_eq!(pick(RuntimeMode::Auto, InteractionMode::Default), None);
    }

    #[test]
    fn slash_menu_matches_by_prefix_on_one_word() {
        assert_eq!(slash_matches("/").len(), SlashCommand::ALL.len());
        assert_eq!(slash_matches("/pl"), [SlashCommand::Plan]);
        assert_eq!(slash_matches("  /PL"), [SlashCommand::Plan]);
        assert_eq!(
            slash_matches("/p"),
            [SlashCommand::Plan, SlashCommand::Push]
        );
        assert!(slash_matches("/nope").is_empty());
        assert!(slash_matches("plan").is_empty());
        assert!(slash_matches("/plan it").is_empty());
        assert!(slash_matches("/plan\nmore").is_empty());
        assert!(slash_matches("").is_empty());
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
        };
        let keys = [key("beta", 1, 50), key("alpha", 3, 10), key("gamma", 2, 90)];
        assert_eq!(project_order(&keys, ProjectOrder::Oldest), [0, 2, 1]);
        assert_eq!(project_order(&keys, ProjectOrder::Name), [1, 0, 2]);
        assert_eq!(project_order(&keys, ProjectOrder::Recent), [2, 0, 1]);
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
            id: tempa_core::ProviderSessionId::generate(),
            thread_id: ThreadId::generate(),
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
        user.text = "fix it".into();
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
    fn power_profile_limits_auto_fetch() {
        use PowerProfile::*;
        assert_eq!(effective_auto_fetch_secs(30, Performance), 30);
        assert_eq!(effective_auto_fetch_secs(30, Balanced), 60);
        assert_eq!(effective_auto_fetch_secs(300, Balanced), 300);
        assert_eq!(effective_auto_fetch_secs(300, BatterySaver), 0);
        assert_eq!(effective_auto_fetch_secs(0, Balanced), 0);
        assert_eq!(effective_auto_fetch_secs(0, Performance), 0);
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
        let dir = std::env::temp_dir().join(format!("tempa-img-{}", std::process::id()));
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
}
