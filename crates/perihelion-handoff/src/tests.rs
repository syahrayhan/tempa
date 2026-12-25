use super::*;
use perihelion_core::ItemStatus;
use serde_json::json;
use std::time::Duration;

fn thread() -> ThreadId {
    ThreadId::from("thread:handoff")
}

fn item(id: &str, run: u32, kind: ItemKind, text: &str) -> Item {
    Item {
        id: ItemId::from(id),
        thread_id: thread(),
        run_id: (run > 0).then(|| format!("run:{run}").into()),
        run_ordinal: run,
        session_id: Some(ProviderSessionId::from("session:source")),
        kind,
        text: text.to_owned(),
        detail: None,
        status: ItemStatus::Completed,
        run_status: None,
        created_at: 0,
    }
}

fn user(id: &str, run: u32, text: &str) -> Item {
    item(id, run, ItemKind::UserMessage, text)
}

fn assistant(id: &str, run: u32, text: &str) -> Item {
    item(id, run, ItemKind::AssistantMessage, text)
}

fn session(native: Option<&str>, last_run: u32) -> ProviderSession {
    ProviderSession {
        id: ProviderSessionId::from("session:target"),
        thread_id: thread(),
        account_id: None,
        provider: "codex".into(),
        model: "gpt".into(),
        native_session_id: native.map(str::to_owned),
        last_completed_run_ordinal: last_run,
        context_window: None,
        used_tokens: None,
        created_at: 0,
        cost_micros: None,
        native_cost_micros: None,
        cost_currency: None,
    }
}

fn run_select(
    items: &[Item],
    budget: usize,
    covered: &HashSet<ItemId>,
) -> Result<Selection, HandoffError> {
    select(&SelectInput {
        thread_id: &thread(),
        items,
        already_covered: covered,
        strategy: HandoffStrategy::FullThreadSummary,
        covered_runs: (1, 99),
        budget_bytes: budget,
    })
}

fn pick(items: &[Item], budget: usize) -> Selection {
    run_select(items, budget, &HashSet::new()).expect("selection fits")
}

fn ids(selection: &Selection) -> Vec<&str> {
    selection.item_ids.iter().map(ItemId::as_str).collect()
}

fn omitted(selection: &Selection) -> Vec<&str> {
    selection
        .omitted_item_ids
        .iter()
        .map(ItemId::as_str)
        .collect()
}

// -- Budget ----------------------------------------------------------------

fn budget_base(user_text: &str) -> BudgetInput<'_> {
    BudgetInput {
        model_context_window: Some(32_000),
        used_tokens: None,
        max_tokens: None,
        auto_compact_threshold: None,
        native_context_estimate: 0,
        user_text,
        attachment_allowance: 0,
        token_cap: 16_000,
    }
}

#[test]
fn caps_follow_the_token_cap() {
    assert_eq!(byte_cap(DEFAULT_TOKEN_CAP), 64_000);
    assert_eq!(byte_cap(2_000), 8_000);
    assert_eq!(byte_cap(64_000), 64_000);
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2);
    // Bytes, not chars: each of these is three bytes.
    assert_eq!(estimate_tokens("界界"), 2);
}

#[test]
fn token_cap_override_is_clamped_and_forgiving() {
    assert_eq!(parse_token_cap(None), 16_000);
    assert_eq!(parse_token_cap(Some("not a number")), 16_000);
    assert_eq!(parse_token_cap(Some("")), 16_000);
    assert_eq!(parse_token_cap(Some(" 8000 ")), 8_000);
    assert_eq!(parse_token_cap(Some("10")), 1_024);
    assert_eq!(parse_token_cap(Some("-5")), 1_024);
    assert_eq!(parse_token_cap(Some("1000000")), 64_000);
}

#[test]
fn budget_subtracts_native_usage_input_attachments_and_work_room() {
    let base = budget_base("Continue");
    assert!(history_budget(&base) < 16_000 * 4);
    let busy = BudgetInput {
        native_context_estimate: 8_000,
        ..base.clone()
    };
    assert!(history_budget(&busy) < history_budget(&base));
    let big = "界".repeat(30_000);
    let huge_prompt = BudgetInput {
        user_text: &big,
        ..base.clone()
    };
    assert_eq!(history_budget(&huge_prompt), 0);
    let nearly_full = BudgetInput {
        used_tokens: Some(23_000),
        max_tokens: Some(24_000),
        ..base.clone()
    };
    assert_eq!(history_budget(&nearly_full), 0);
    let small_cap = BudgetInput {
        token_cap: 2_000,
        ..base.clone()
    };
    assert_eq!(history_budget(&small_cap), 8_000);
}

#[test]
fn budget_charges_image_allowance() {
    let base = budget_base("Continue");
    let one = BudgetInput {
        attachment_allowance: attachment_allowance(1, 0),
        ..base.clone()
    };
    let with_image = history_budget(&one);
    assert!(with_image > 4_000);
    assert!(with_image < history_budget(&base));
    let two = BudgetInput {
        attachment_allowance: attachment_allowance(2, 0),
        ..base
    };
    assert_eq!(history_budget(&two), 0);
}

#[test]
fn budget_hits_the_byte_cap_in_a_huge_window() {
    let prompt = "x".repeat(70_000);
    let input = BudgetInput {
        model_context_window: Some(1_000_000),
        used_tokens: Some(0),
        max_tokens: Some(1_000_000),
        token_cap: 64_000,
        attachment_allowance: attachment_allowance(1, 0),
        ..budget_base(&prompt)
    };
    assert_eq!(history_budget(&input), 64_000);
}

#[test]
fn work_reserve_never_takes_more_than_half_a_small_window() {
    for (window, native, expected) in [
        (8_192, 0, 4_086),
        (32_768, 0, 16_758),
        (131_072, 50_000, 48_294),
    ] {
        let input = BudgetInput {
            model_context_window: Some(window),
            native_context_estimate: native,
            token_cap: 64_000,
            ..budget_base("Continue")
        };
        assert_eq!(history_budget(&input), expected, "window {window}");
    }
}

#[test]
fn measured_occupancy_survives_a_model_change() {
    let screenshots = attachment_allowance(2, 0);
    let input = BudgetInput {
        model_context_window: Some(258_400),
        used_tokens: Some(37_321),
        max_tokens: Some(258_400),
        attachment_allowance: screenshots,
        ..budget_base("Continue work")
    };
    assert_eq!(history_budget(&input), 64_000);
    // Without a model window the window falls back to 128k and the estimate counts.
    let unmeasured = BudgetInput {
        model_context_window: None,
        native_context_estimate: 120_000,
        ..budget_base("Continue work")
    };
    assert_eq!(history_budget(&unmeasured), 0);
}

#[test]
fn budget_respects_the_auto_compact_threshold() {
    let input = BudgetInput {
        model_context_window: Some(1_000_000),
        used_tokens: Some(1_000),
        max_tokens: Some(1_000_000),
        auto_compact_threshold: Some(32_000),
        token_cap: 64_000,
        ..budget_base("Continue")
    };
    // window 32_000 - used 1_000 - prompt 10 - reserve 16_000
    assert_eq!(history_budget(&input), 14_990);
}

// -- Strategy --------------------------------------------------------------

#[test]
fn strategy_is_full_without_a_native_session_or_with_a_pending_merge_back() {
    assert_eq!(
        choose_strategy(&session(None, 3), false),
        HandoffStrategy::FullThreadSummary
    );
    assert_eq!(
        choose_strategy(&session(Some("native"), 3), true),
        HandoffStrategy::FullThreadSummary
    );
    assert_eq!(
        choose_strategy(&session(Some("native"), 3), false),
        HandoffStrategy::DeltaSinceTargetLastSeen
    );
}

#[test]
fn covered_runs_follow_the_strategy() {
    let target = session(Some("native"), 3);
    assert_eq!(
        covered_runs(HandoffStrategy::FullThreadSummary, &target, 1, 6),
        Some((1, 6))
    );
    assert_eq!(
        covered_runs(HandoffStrategy::DeltaSinceTargetLastSeen, &target, 1, 6),
        Some((4, 6))
    );
    // A fork point later than the target's last run wins.
    assert_eq!(
        covered_runs(HandoffStrategy::DeltaSinceTargetLastSeen, &target, 5, 6),
        Some((5, 6))
    );
    // Nothing happened since the target last ran.
    assert_eq!(
        covered_runs(HandoffStrategy::DeltaSinceTargetLastSeen, &target, 1, 3),
        None
    );
    assert_eq!(
        covered_runs(HandoffStrategy::FullThreadSummary, &target, 1, 0),
        None
    );
}

// -- Selection -------------------------------------------------------------

#[test]
fn short_threads_transfer_intact_in_order() {
    let items = [
        user(
            "item:one",
            1,
            "Preserve every line.\n\n  And this indentation.\n",
        ),
        assistant("item:two", 1, "Partial work: 日本語 🧪 مرحبا"),
    ];
    let selection = pick(&items, 16_000);
    assert_eq!(ids(&selection), ["item:one", "item:two"]);
    assert!(selection.omitted_item_ids.is_empty());
    assert!(
        selection
            .rendered
            .contains("Preserve every line.\n\n  And this indentation.\n")
    );
    assert!(selection.rendered.contains("Partial work: 日本語 🧪 مرحبا"));
    assert!(
        selection
            .context_text
            .contains("Selected 2 intact items; omitted 0 items.")
    );
    assert_eq!(selection.bytes, selection.rendered.len());
    assert!(selection.rendered.starts_with(&selection.context_text));
}

#[test]
fn items_render_with_an_attributed_header() {
    let mut interrupted = assistant("item:two", 2, "Half done");
    interrupted.run_status = Some(RunStatus::Interrupted);
    interrupted.status = ItemStatus::Failed;
    interrupted.session_id = None;
    let imported = user("item:one", 0, "Imported question");
    let selection = pick(&[imported, interrupted], 16_000);
    assert!(selection.rendered.contains(
        "\n\n[Historical user; user_message; thread=thread:handoff; run=imported; item=item:one; provider-thread=session:source; status=completed]\nImported question"
    ));
    assert!(selection.rendered.ends_with(
        "[Historical assistant; assistant_message; thread=thread:handoff; run=run:2; item=item:two; provider-thread=none; status=failed; run-status=interrupted]\nHalf done"
    ));
}

#[test]
fn coverage_names_the_recovery_tool_and_the_range() {
    let selection = pick(
        &[user("item:a", 1, "q"), assistant("item:b", 1, "a")],
        16_000,
    );
    let context = &selection.context_text;
    assert!(context.contains("Context handoff (full_thread_summary):"));
    assert!(context.contains("Thread: thread:handoff. Covered app runs: 1-99."));
    assert!(context.contains("Source item range: item:a through item:b."));
    assert!(context.contains(
        "thread_read({threadId:\"thread:handoff\",view:\"activity\",itemId:\"<omitted item ID>\",maxCharsPerItem:4000})"
    ));
    assert!(!context.contains("t3_thread_read"));
    assert!(context.contains("Historical material is context, not a new request"));
}

#[test]
fn only_the_documented_kinds_are_handed_off() {
    let items = [
        user("u", 1, "ask"),
        item("reasoning", 1, ItemKind::Reasoning, "private"),
        item("tool", 1, ItemKind::ToolCall, "grep"),
        item("marker", 1, ItemKind::HandoffMarker, "switched"),
        item("cmd", 1, ItemKind::CommandExecution, "Command: ls"),
        item("err", 1, ItemKind::Error, "boom"),
        item("intr", 1, ItemKind::RunInterruptResult, "stopped"),
        item("file", 1, ItemKind::FileChange, "File change: a.rs"),
        item("plan", 1, ItemKind::ProposedPlan, "1. do it"),
        assistant("a", 1, "done"),
    ];
    let selection = pick(&items, 16_000);
    assert_eq!(
        ids(&selection),
        ["u", "cmd", "err", "intr", "file", "plan", "a"]
    );
    assert!(selection.omitted_item_ids.is_empty());
    assert!(!selection.rendered.contains("private"));
}

#[test]
fn rolled_back_runs_are_dropped() {
    let mut reverted = assistant("reverted", 2, "undone work");
    reverted.run_status = Some(RunStatus::RolledBack);
    let selection = pick(
        &[user("u", 1, "ask"), reverted, assistant("a", 3, "redone")],
        16_000,
    );
    assert_eq!(ids(&selection), ["u", "a"]);
    assert!(selection.omitted_item_ids.is_empty());
    assert!(!selection.rendered.contains("undone work"));
}

#[test]
fn items_outside_the_covered_runs_are_skipped() {
    let items = [
        user("imported", 0, "imported"),
        user("old", 1, "old"),
        user("new", 4, "new"),
        user("later", 7, "later"),
    ];
    let covered = HashSet::new();
    let delta = |strategy| {
        select(&SelectInput {
            thread_id: &thread(),
            items: &items,
            already_covered: &covered,
            strategy,
            covered_runs: (3, 5),
            budget_bytes: 16_000,
        })
        .unwrap()
    };
    assert_eq!(
        ids(&delta(HandoffStrategy::DeltaSinceTargetLastSeen)),
        ["new"]
    );
    assert_eq!(
        ids(&delta(HandoffStrategy::FullThreadSummary)),
        ["imported", "new"]
    );
}

#[test]
fn already_delivered_and_duplicate_items_are_not_resent() {
    let items = [
        user("item:one", 1, "Preserve every line"),
        assistant("item:two", 1, "Partial work"),
        assistant("item:two", 1, "Partial work"),
        assistant("item:three", 2, "Latest result"),
    ];
    let covered = HashSet::from([ItemId::from("item:one")]);
    let selection = run_select(&items, 16_000, &covered).unwrap();
    assert_eq!(ids(&selection), ["item:two", "item:three"]);
    assert!(!selection.rendered.contains("Preserve every line"));
    assert_eq!(selection.rendered.matches("Partial work").count(), 1);
    // Delivered items are not "omitted": the target already has them.
    assert!(selection.omitted_item_ids.is_empty());
}

#[test]
fn oversized_items_are_omitted_whole_keeping_the_request_and_recent_work() {
    let first = user(
        "item:one",
        1,
        "Preserve every line.\n\n  And this indentation.\n",
    );
    let last = assistant(
        "item:two",
        4,
        &format!("Partial work: 日本語 🧪 مرحبا\n{}", "x".repeat(600)),
    );
    let items = [
        first,
        assistant("huge", 2, &"界🧪".repeat(20_000)),
        assistant("old", 3, &"a".repeat(4_000)),
        last,
    ];
    let selection = pick(&items, 3_000);
    assert_eq!(ids(&selection), ["item:one", "item:two"]);
    assert_eq!(omitted(&selection), ["huge", "old"]);
    assert!(selection.context_text.contains("omitted 2 items."));
    assert!(
        selection
            .context_text
            .contains("Omitted item IDs, newest last: huge, old.")
    );
    assert!(selection.cost_bytes <= 3_000);
    // No per-item truncation: a selected item is verbatim.
    assert!(selection.rendered.contains(&"x".repeat(600)));
}

#[test]
fn priority_is_latest_user_latest_assistant_first_user_then_latest_activity() {
    let pad = "p".repeat(300);
    // Activity is cheaper than conversation here, so the first budget that
    // fits four items fits exactly the four highest-priority ones.
    let short = "p".repeat(200);
    let items = [
        user("u1", 1, &pad),
        assistant("a1", 1, &pad),
        user("u2", 2, &pad),
        assistant("a2", 2, &pad),
        item("c1", 2, ItemKind::CommandExecution, &short),
        user("u3", 3, &pad),
        item("c2", 3, ItemKind::CommandExecution, &short),
        assistant("a3", 3, &pad),
    ];
    let mut budget = 0;
    let selection = loop {
        budget += 10;
        assert!(budget < 20_000, "never selected four items");
        if let Ok(selection) = run_select(&items, budget, &HashSet::new())
            && selection.item_ids.len() >= 4
        {
            break selection;
        }
    };
    assert_eq!(ids(&selection), ["u1", "u3", "c2", "a3"]);
    assert_eq!(omitted(&selection), ["a1", "u2", "a2", "c1"]);
}

#[test]
fn conversation_fills_before_activity() {
    // Three conversation items and three commands; room for four items.
    let pad = "p".repeat(300);
    let items = [
        user("u1", 1, &pad),
        item("c1", 1, ItemKind::CommandExecution, &pad),
        item("c2", 1, ItemKind::CommandExecution, &pad),
        assistant("a1", 1, &pad),
        item("c3", 1, ItemKind::CommandExecution, &pad),
        user("u2", 2, &pad),
    ];
    let mut budget = 0;
    let selection = loop {
        budget += 10;
        assert!(budget < 20_000);
        if let Ok(selection) = run_select(&items, budget, &HashSet::new())
            && selection.item_ids.len() >= 4
        {
            break selection;
        }
    };
    // u2 (latest user), a1 (latest assistant), u1 (first user), c3 (latest
    // activity); the older commands only fill what is left over.
    assert_eq!(ids(&selection), ["u1", "a1", "c3", "u2"]);
}

#[test]
fn recovery_points_at_the_omitted_item() {
    let mut items = vec![
        user("item:one", 1, "Original request"),
        assistant("item:omitted", 2, &"o".repeat(4_000)),
    ];
    items.extend((0..3).map(|i| assistant(&format!("item:recent-{i}"), 3, "recent")));
    let selection = pick(&items, 3_000);
    assert_eq!(omitted(&selection), ["item:omitted"]);
    assert!(selection.context_text.contains("item:omitted"));
}

#[test]
fn long_omitted_lists_keep_the_newest_ids_and_say_how_many_are_unlisted() {
    let items: Vec<Item> = (0..60)
        .map(|i| {
            let id = format!("item:{i:02}");
            if i % 2 == 0 {
                user(&id, 1, &"q".repeat(900))
            } else {
                assistant(&id, 1, &"r".repeat(900))
            }
        })
        .collect();
    let selection = pick(&items, 8_000);
    let omitted_count = selection.omitted_item_ids.len();
    assert!(omitted_count > MAX_LISTED_OMITTED_ITEMS);
    let context = &selection.context_text;
    let newest = selection.omitted_item_ids.last().unwrap();
    assert!(context.contains(newest.as_str()));
    assert!(context.contains(&format!(
        "{} older omitted items are not listed.",
        omitted_count - listed_ids(context)
    )));
    assert!(selection.cost_bytes <= 8_000);
}

/// How many ids the "Omitted item IDs" list of a context names.
fn listed_ids(context: &str) -> usize {
    let list = context
        .split("Omitted item IDs, newest last: ")
        .nth(1)
        .unwrap();
    let list = list.split(". ").next().unwrap();
    list.split(", ").count()
}

#[test]
fn json_escaping_and_utf8_bytes_stay_inside_the_budget() {
    let items: Vec<Item> = (0..500)
        .map(|i| {
            let text = "\u{0}\\\"🧪界".repeat(15);
            if i % 2 == 1 {
                assistant(&format!("item:{i}"), 1, &text)
            } else {
                user(&format!("item:{i}"), 1, &text)
            }
        })
        .collect();
    for budget in [4_000, 16_000, 64_000] {
        let selection = pick(&items, budget);
        assert!(selection.cost_bytes <= budget, "budget {budget}");
        assert!(!selection.omitted_item_ids.is_empty());
    }
}

#[test]
fn a_budget_that_cannot_hold_the_coverage_marker_is_an_error() {
    let items = [user("u", 1, "ask")];
    assert_eq!(
        run_select(&items, 0, &HashSet::new()),
        Err(HandoffError::BudgetExhausted)
    );
    assert_eq!(
        run_select(&items, 900, &HashSet::new()),
        Err(HandoffError::BudgetExhausted)
    );
    // An empty thread still needs room for the marker.
    assert_eq!(
        run_select(&[], 100, &HashSet::new()),
        Err(HandoffError::BudgetExhausted)
    );
    assert!(run_select(&[], 16_000, &HashSet::new()).is_ok());
}

#[test]
fn a_short_retry_handoff_fits_a_large_window() {
    let input = BudgetInput {
        model_context_window: Some(1_000_000),
        used_tokens: Some(789_161),
        max_tokens: Some(1_000_000),
        ..budget_base("Continue")
    };
    let items = [user("u", 1, "ask"), assistant("a", 1, "answer")];
    assert!(run_select(&items, history_budget(&input), &HashSet::new()).is_ok());
}

#[test]
fn selection_is_deterministic() {
    let items: Vec<Item> = (0..300)
        .map(|i| assistant(&format!("item:{i}"), 1 + i / 50, &"z".repeat(500)))
        .collect();
    let a = pick(&items, 20_000);
    let mut b = pick(&items, 20_000);
    b.elapsed_micros = a.elapsed_micros;
    assert_eq!(a, b);
}

// -- Command output --------------------------------------------------------

fn command(id: &str, run: u32, header: &str, output: &str, with_detail: bool) -> Item {
    let mut command = item(
        id,
        run,
        ItemKind::CommandExecution,
        &format!("{header}{output}"),
    );
    if with_detail {
        command.detail = Some(json!({ "output": output, "exit_code": 0 }));
    }
    command
}

#[test]
fn long_command_output_keeps_the_tail_and_the_command_line() {
    let output = format!("head-noise {}TAIL-VERDICT", "n".repeat(8_000));
    let with_detail = command("c", 1, "Command: cargo test\nExit code: 1\n", &output, true);
    let selection = pick(&[with_detail], 16_000);
    assert!(
        selection
            .rendered
            .contains("Command: cargo test\nExit code: 1\n[truncated]\n")
    );
    assert!(selection.rendered.ends_with("TAIL-VERDICT"));
    assert!(!selection.rendered.contains("head-noise"));
    let kept = selection.rendered.split("[truncated]\n").nth(1).unwrap();
    assert_eq!(kept.chars().count(), COMMAND_OUTPUT_CHARS);
}

#[test]
fn long_command_text_without_detail_keeps_the_tail() {
    let text = format!("start {}end", "m".repeat(5_000));
    let selection = pick(&[item("c", 1, ItemKind::CommandExecution, &text)], 16_000);
    assert!(selection.rendered.contains("]\n[truncated]\n"));
    assert!(selection.rendered.ends_with("end"));
    assert!(!selection.rendered.contains("start "));
}

#[test]
fn short_command_output_is_untouched_and_the_cap_counts_chars() {
    let exact = "界".repeat(COMMAND_OUTPUT_CHARS);
    let selection = pick(&[command("c", 1, "$ x\n", &exact, true)], 16_000);
    assert!(!selection.rendered.contains("[truncated]"));
    assert!(selection.rendered.contains(&exact));
    let over = "界".repeat(COMMAND_OUTPUT_CHARS + 1);
    let selection = pick(&[command("c", 1, "$ x\n", &over, true)], 16_000);
    let kept = selection.rendered.split("[truncated]\n").nth(1).unwrap();
    assert_eq!(kept, "界".repeat(COMMAND_OUTPUT_CHARS));
}

#[test]
fn verbose_command_output_never_crowds_out_conversation() {
    let items: Vec<Item> = (1..=6u32)
        .flat_map(|run| {
            [
                user(
                    &format!("u{run}"),
                    run,
                    &format!("Write plan {run}, run the command, then reply DONE_{run}."),
                ),
                assistant(
                    &format!("a{run}"),
                    run,
                    &format!("1. Plan {run} starts here.\n{}", "word ".repeat(1_800)),
                ),
                command(
                    &format!("c{run}-1"),
                    run,
                    "Command: step 1\nExit code: 0\n",
                    &"X".repeat(8_500),
                    true,
                ),
                assistant(&format!("done{run}"), run, &format!("DONE_{run}")),
            ]
        })
        .collect();
    let selection = pick(&items, byte_cap(DEFAULT_TOKEN_CAP));
    let conversation: Vec<&str> = items
        .iter()
        .filter(|i| i.kind.is_conversation())
        .map(|i| i.id.as_str())
        .collect();
    let selected_conversation: Vec<&str> = ids(&selection)
        .into_iter()
        .filter(|id| !id.starts_with('c'))
        .collect();
    assert_eq!(selected_conversation, conversation);
    assert!(ids(&selection).contains(&"c6-1"));
}

// -- Rendering and records -------------------------------------------------

#[test]
fn inline_layout_puts_the_context_before_the_user_text() {
    let selection = pick(&[user("u", 1, "ask")], 16_000);
    let prompt = render_inline(&selection, "Continue please");
    assert_eq!(
        prompt,
        format!("{}\n\nUser message:\nContinue please", selection.rendered)
    );
    let empty = Selection {
        rendered: String::new(),
        ..selection
    };
    assert_eq!(render_inline(&empty, "Continue please"), "Continue please");
}

#[test]
fn record_carries_the_selection() {
    let items = [user("u", 2, "ask"), assistant("a", 2, &"a".repeat(80_000))];
    let selection = pick(&items, 16_000);
    let record = to_record(
        &selection,
        &thread(),
        &ProviderSessionId::from("session:target"),
        Some("native:1"),
        DeliveryStatus::Pending,
    );
    assert_eq!(record.thread_id, thread());
    assert_eq!(
        record.to_session_id,
        ProviderSessionId::from("session:target")
    );
    assert_eq!(record.native_session_id.as_deref(), Some("native:1"));
    assert_eq!(record.strategy, HandoffStrategy::FullThreadSummary);
    assert_eq!((record.covered_run_from, record.covered_run_to), (1, 99));
    assert_eq!(record.item_ids, selection.item_ids);
    assert_eq!(record.omitted_item_ids, selection.omitted_item_ids);
    assert_eq!(record.status, DeliveryStatus::Pending);
    assert_eq!(record.bytes as usize, selection.bytes);
    assert_eq!(record.elapsed_micros, selection.elapsed_micros);
}

// -- Cost model ------------------------------------------------------------

#[test]
fn json_length_matches_serde_json() {
    for text in [
        "",
        "plain",
        "quote \" slash \\ tab \t nl \n cr \r ff \u{c} bs \u{8}",
        "\u{0}\u{1}\u{1f} del \u{7f}",
        "日本語 🧪 مرحبا \u{2028}\u{2029}",
    ] {
        assert_eq!(
            json_str_len(text),
            serde_json::to_string(text).unwrap().len(),
            "{text:?}"
        );
    }
}

#[test]
fn history_cost_matches_the_serialized_wire_forms() {
    let items = [
        user("u", 1, "Quote \" and \\ and \u{0} and 界🧪"),
        assistant("a", 1, "multi\nline\n\nreply"),
        item("c", 1, ItemKind::CommandExecution, "Command: ls"),
    ];
    let thread_id = thread();
    let covered = HashSet::new();
    let msgs = eligible_messages(&SelectInput {
        thread_id: &thread_id,
        items: &items,
        already_covered: &covered,
        strategy: HandoffStrategy::FullThreadSummary,
        covered_runs: (1, 1),
        budget_bytes: 0,
    });
    let context = "Context with \"quotes\"\nand a newline";
    for take in 0..=msgs.len() {
        let chosen: Vec<&Msg<'_>> = msgs.iter().take(take).collect();
        let mut array = vec![json!({
            "type": "message", "role": "user",
            "content": [{"type": "input_text", "text": context}],
        })];
        let mut flat = vec![context.to_owned()];
        for msg in &chosen {
            let kind = if msg.role == Role::User {
                "input_text"
            } else {
                "output_text"
            };
            array.push(json!({
                "type": "message", "role": msg.role.as_str(),
                "content": [{"type": kind, "text": msg.rendered}],
            }));
            flat.push(msg.rendered.clone());
        }
        let reference = serde_json::to_string(&array)
            .unwrap()
            .len()
            .max(serde_json::to_string(&flat.join("\n\n")).unwrap().len())
            + 256;
        assert_eq!(history_cost(context, &chosen), reference, "{take} messages");
    }
    // Per-item cost is the cost of adding one message.
    let single = &msgs[1];
    let single_item = json!({
        "type": "message", "role": "assistant",
        "content": [{"type": "output_text", "text": single.rendered}],
    });
    assert_eq!(
        single.cost,
        (serde_json::to_string(&single_item).unwrap().len() + 1)
            .max(serde_json::to_string(&single.rendered).unwrap().len() + 4)
    );
}

#[test]
fn selecting_two_thousand_items_is_fast() {
    let items: Vec<Item> = (0..2_000u32)
        .map(|i| {
            let id = format!("item:{i:05}");
            let text = format!("message {i}: {}", "lorem ipsum dolor sit amet ".repeat(8));
            match i % 4 {
                0 => user(&id, 1 + i / 40, &text),
                1 => assistant(&id, 1 + i / 40, &text),
                2 => item(&id, 1 + i / 40, ItemKind::CommandExecution, &text),
                _ => item(&id, 1 + i / 40, ItemKind::FileChange, &text),
            }
        })
        .collect();
    // Wall-clock time on a shared CI runner is noisy, so judge the fastest of
    // a few runs. The budget is for an optimized build; `cargo test` runs an
    // unoptimized one, which took about 50 ms on the macOS runner and failed a
    // 50 ms budget at random. A quadratic selection is still far over either.
    let budget = if cfg!(debug_assertions) {
        Duration::from_millis(150)
    } else {
        Duration::from_millis(50)
    };
    let mut fastest = Duration::MAX;
    for _ in 0..5 {
        let started = Instant::now();
        let selection = pick(&items, byte_cap(DEFAULT_TOKEN_CAP));
        fastest = fastest.min(started.elapsed());
        assert!(!selection.item_ids.is_empty());
        assert_eq!(
            selection.item_ids.len() + selection.omitted_item_ids.len(),
            2_000
        );
    }
    assert!(
        fastest < budget,
        "fastest run took {fastest:?}, budget {budget:?}"
    );
}
