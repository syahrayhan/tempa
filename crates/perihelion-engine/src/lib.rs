//! The UI-independent orchestration layer of Perihelion.
//!
//! [`Engine`] glues the lower crates together: it keeps projects, threads and
//! git worktrees ([`perihelion_store`], [`perihelion_git`]), plans every user turn with
//! portable context handoff when the user switches provider or model in the
//! middle of a thread ([`perihelion_handoff`]), records what the agent does into
//! the thread history ([`TurnRecorder`]), forks threads and merges them back,
//! runs best-of-N comparisons of several agents on one task, watches the CI
//! of a thread's pull request (auto-fix), ships a branch from push to merge
//! (Ship it) and starts threads from issues,
//! keeps code-anchored memory ([`perihelion_memory`]) and exposes change review
//! (changes, diffs, checkpoints).
//!
//! Everything is synchronous. [`Engine`] is cheap to clone and `Send + Sync`;
//! call the blocking methods ([`Engine::connect`] in particular) from a
//! background thread.
//!
//! A turn looks like this:
//!
//! 1. [`Engine::begin_turn`] creates the run, inserts the user message,
//!    checkpoints the work tree and builds the prompt text (memory preamble
//!    and handoff included). It returns a [`TurnPlan`].
//!    When the agent process had to be (re)started, the caller first connects
//!    ([`Engine::connect`]) and tries [`Engine::restore_native_session`]; the
//!    native session counts as alive for `begin_turn` when it came back.
//! 2. The caller opens a native session when
//!    [`TurnPlan::needs_new_native_session`] is set, and sends
//!    [`TurnPlan::prompt_text`].
//! 3. Every [`perihelion_acp::AgentEvent`] goes through
//!    [`TurnRecorder::apply`], which writes the history and returns the item
//!    changes for the UI. Permission requests surface through
//!    [`TurnRecorder::pending_permission`].

mod accounts;
mod agent_browser;
mod agent_requests;
mod agent_tools;
mod announce;
mod antigravity_sign_in;
mod app_commands;
mod app_log;
mod app_socket;
mod auto_pull;
mod background;
mod bridge;
mod browser;
mod browser_import;
mod browser_profiles;
mod chat_tools;
mod check;
mod ci_fix;
mod claude_chrome;
mod cleanup;
mod cli_path;
mod clock;
mod code_workspace;
mod compare;
mod composer_text;
mod conflicts;
mod deep_link;
mod delegation;
mod demo;
mod devices;
pub mod diagnostics;
mod discover;
mod engine;
mod error;
mod fallback_model;
mod file_copy;
mod file_link;
pub mod file_log;
mod file_rewind;
mod fork;
mod fresh_session;
mod github_accounts;
mod history_import;
mod history_swipe;
mod html_render;
mod idle_compaction;
mod import;
mod interrupted;
mod keep_awake;
mod kept_files;
mod keybindings;
mod layout;
pub use kept_files::remove_recording;
mod find;
mod licenses;
mod limit_sources;
mod limits;
mod linked;
mod linked_lines;
pub mod markdown_depth;
pub use find::visible_markdown;
mod managed_policy;
pub mod math;
mod mcp_config;
mod mcp_gateway;
mod mcp_import;
mod mcp_oauth;
mod mcp_server;
mod mcp_tools;
mod memory;
mod mentionable;
mod merged;
mod multitask;
mod open_vsx;
mod opencode_rules;
mod outputs;
mod outside_agents;
mod pages;
pub mod palette_search;
mod permission_modes;
mod permission_rules;
mod pr_drafts;
mod pr_prefs;
mod pr_prompts;
mod pr_timeline;
mod pr_views;
mod preview;
mod processes;
mod project_actions;
mod project_agents;
mod project_defaults;
mod project_meta;
mod project_settings;
mod project_tools;
mod projects;
mod provider_auto_update;
mod provider_instance;
mod provider_usage;
mod questions;
mod recent_threads;
mod recorder;
mod references;
mod registry;
mod repos;
mod reset_credits;
mod resource_history;
mod resume;
mod review_feedback;
mod rewind;
mod row_layout;
mod runs;
mod schedule;
mod schedule_tools;
mod scheduled_tasks;
mod scratch;
mod secret_keys;
mod secret_provider;
mod secret_requests;
mod secrets;
mod servers;
mod settings;
mod settle;
mod sha256;
mod ship;
mod side_chat;
mod sidebar;
mod skills;
pub mod snapshots;
mod snooze;
mod source_hosts;
pub use source_hosts::SignInField;
mod spec;
mod spotlight;
mod stash;
mod static_svg;
mod subagents;
mod task_clock;
mod task_results;
mod text_generation;
mod thread_groups;
pub use open_vsx::{ThemeExtension, ThemeRegistry, ThemeSort};
mod theme_color;
mod theme_file;
mod theme_palettes;
mod theme_tools;
mod theme_vscode;
mod threads;
mod tool_approvals;
mod tool_calls;
mod tool_pruning;
mod tour;
mod trackers;
mod triage;
mod turn;
mod turn_changes;
mod untrusted;
mod usage;
mod voice;
mod vsix;
mod watch;
mod window_state;
mod workspace_choice;
mod workspace_folder;
mod worktree_setup;
mod worktree_tools;

pub use agent_browser::{
    BrowserCommand, BrowserRequest, EVALUATE_BYTES, HIDDEN, MAX_AGENT_TABS, Mask, SCREENSHOT_WIDTH,
    SNAPSHOT_TEXT, agent_url, cut, page_block, page_json, page_url_allowed, parse_browser_request,
};
pub use app_log::{LogTail, log_tail};
pub use app_socket::{
    AppAnswer, AppCall, AppCallError, AppClaim, AppCommand, AppInstance, ClientToken, call_app,
    claim_app,
};
pub use bridge::{Bridge, BridgeCall, BridgeCalls, BridgeReply, BridgeSession};
pub use deep_link::{
    DeepLink, LINK_PROMPT_MAX, LINK_SCHEME, LinkWants, LinkedPrompt, new_chat_link,
    parse_deep_link, reads_as_it_is, repo_link_name,
};
pub use github_accounts::{GithubHost, GithubProjectAccount, GithubStatus, LoginScope};
pub use managed_policy::{
    ManagedPolicy, POLICY_PATH, POLICY_SAMPLE, manageable_settings, policy_check, policy_profile,
    sign_policy,
};
pub use mcp_config::{McpLaunch, replaced_by};
pub use mcp_gateway::apps::{
    MCP_APP_HEIGHT, McpApp, McpAppCall, McpAppDone, McpAppRequest, McpAppStep, mcp_app_document,
    mcp_app_of,
};
pub use mcp_gateway::run_relay_from_env;
pub use mcp_import::FoundMcpServer;
pub use mcp_oauth::McpSignIn;
pub use outside_agents::{
    AGENT_MCP_ENV, ClientTier, OUTSIDE_TOKEN_ENV, OutsideClient, OutsideStep, serve_outside_mcp,
};
pub use pages::{
    PageSource, PrEntry, PrGroup, Viewers, group_prs, partial_matches, review_requested, says,
};
pub use perihelion_git::HostLogins;
pub use pr_drafts::PrDrafts;
pub use pr_prefs::choose_merge_method;
pub use pr_prompts::{
    PrRef, ReviewComments, ask_prompt, ask_stop_prompt, chat_lines_prompt, chat_note_prompt,
    chat_thread_prompt, explain_prompt, fix_check_prompt, fix_findings_prompt, fix_note_prompt,
    fix_thread_prompt, has_findings, resolve_conflicts_prompt,
};
pub use pr_timeline::{TimelineEvent, timeline};
pub use pr_views::{
    ChecksFilter, DraftFilter, IssueListFilter, IssueWho, PrInvolvement, PrListFilter, PrListSort,
    PrListState, ReviewFilter, SavedIssueView, SavedPrView,
};
pub use project_settings::{InheritedDefaults, Resolved, Source, Submodules, ThreadEnv};
pub use provider_instance::{
    EnvMerge, account_denied, literal_args, merge_env_rows, scope_provider,
};
pub use references::{ChatExcerpt, ChatReferencePreview, REFERENCE_DIVIDER};
pub use secret_keys::{PastedKey, key_name_problem, pasted_key_reference, pasted_keys};
pub use secret_provider::{SecretProvider, is_secret_reference};
pub use secret_requests::{REQUEST_SECRET_TOOL, SecretAsk, SecretField, Unsaved as SecretUnsaved};
pub use secrets::EnvVar;
pub use secrets::SavedSecret;
pub use settle::PullNow;
pub use skills::{Skill, skill_instructions};
pub use text_generation::guide::{
    Attention, AttentionKind, Excerpt, GUIDES_OFF, GuideFile, GuideNote, GuideRun, GuideStop,
    GuideTarget, ReviewGuide,
};
pub use trackers::{
    CreatedIssue, TrackerAccount, TrackerAction, TrackerBinding, TrackerCredential, TrackerIssue,
    TrackerIssueDetail, TrackerKind, TrackerScope, TrackerState, jira_host, tracker_url_key,
};
pub use voice::{
    Access, Capture, CloudKind, CustomWord, Destination, DraftAround, MAX_RECORDING_SAMPLES,
    MAX_WORDS, Microphone, READ_CLOUDS, SAMPLE_RATE, ShortcutMode, Speech, SpeechCatalog,
    SpeechModel, SpeechReply, SpeechRequest, SpeechSender, SpeechService, SpeechVoice, SpokenWord,
    VoiceHost, VoiceSettings, apply_words, base64_encode, estimated_words, merge_words,
    pick_microphone, read_company, read_label, remove_fillers, sentence_start, spaced, speakable,
    speech_only, speech_pieces, spoken_offset, spoken_word_start, wav, word_at,
};

pub use accounts::{
    MANAGED_PROVIDERS, MULTI_ACCOUNT_PROVIDERS, ProviderAccount, ProviderProfileUse, instances,
    is_managed_provider, supported_named_provider, supports_accounts,
};
pub use agent_requests::{AgentRequest, ChatProgress};
pub use agent_tools::{AgentAnswer, AgentEffect, is_agent_tool};
pub use announce::{Activity, Announcer, Heard, ScreenReaderAnnouncements, TurnStatus};
pub use auto_pull::Checkout;
pub use background::{Background, HostPower, host_power};
pub use browser::{
    BROWSER_ZOOM_LEVELS, BrowserViewport, RESPONSIVE_VIEWPORT, VIEWPORT_MIN_SIDE, VIEWPORT_PRESETS,
    ViewportPreset, address_or_search, drag_viewport, fit_viewport, is_search_template,
    link_opens_in_app, resize_viewport, step_zoom,
};
pub use browser_import::{
    ImportEngine, ImportSource, ImportedCookie, ImportedCookies, SourceProfile,
    browser_keychain_secret, import_sources, read_browser_cookies,
};
pub use browser_profiles::{
    BROWSER_PROFILE_NAME_MAX, BrowserProfile, DEFAULT_PROFILE, INCOGNITO_PROFILE,
    MAX_BROWSER_PROFILES, profile_store_id,
};
pub use chat_tools::MergedFork;
pub use check::{CHECK_TIMEOUT, CheckOutcome, CheckProblem, Severity, run_check_script};
pub use ci_fix::{CiFix, CiWatch, MAX_CI_FIX_ATTEMPTS, ci_fix_prompt, issue_prompt};
pub use cleanup::{
    CleanupCandidate, CleanupEntry, CleanupOutcome, CleanupPlan, CleanupReport, CleanupRules,
    CleanupScope, FolderUse, KeepWhen, LocalCommits, PrOf, ProjectCleanup, RemovalClaim,
};
pub use cli_path::{CliCommand, CliPath};
pub use clock::{format_time, set_system_twelve_hour, set_time_format, time_of_day, twelve_hour};
pub use code_workspace::{WorkspaceFolder, WorkspaceImport};
pub use compare::{
    CandidateStatus, CompareCandidate, Comparison, ComparisonPick, MAX_COMPARE_AGENTS,
    MIN_COMPARE_AGENTS,
};
pub use composer_text::{
    ComposerEdit, Style as ComposerStyle, enter_stays_in_code, indent as indent_composer,
    new_line as composer_new_line, styles as composer_styles,
};
pub use conflicts::{BaseUpdate, conflict_prompt};
pub use delegation::{
    AgentCatalog, AgentEntry, ChatPick, DelegatedTask, MAX_ACTIVE_TASKS, MAX_TASK_DEPTH,
    is_tuning_option,
};
pub use devices::{
    AGENT_DEVICE_VERSION, AndroidSdk, ColorFilter as DeviceColorFilter, DEVICE_HUB_PACKAGE,
    DEVICE_HUB_VERSION, Decision as PermissionDecision, Device, DeviceAction, DeviceContext,
    DeviceDetail, DeviceEventLine, DeviceOutcome, DeviceSettings, DeviceSource, DeviceSourceKind,
    Devices, Env as DeviceEnv, Fold as DeviceFold, HostReport, HubAccess,
    LOCAL_SOURCE as LOCAL_DEVICE_SOURCE, Listing, MachineGateway as DeviceMachineGateway,
    Orientation as DeviceOrientation, Permission as DevicePermission, Platform,
    PlatformAvailability, ScreenFrame, SourceListing as DeviceSourceListing,
    SourceState as DeviceSourceState, SourceStatus as DeviceSourceStatus,
    TextSize as DeviceTextSize, Toggle as DeviceToggle, ToolVersions, clear_screenshot_files,
};
pub use engine::{AgentChoice, Engine, StorageStats, disabled_message};
pub use error::{Error, Result};
pub use fallback_model::used_up_window;
pub use file_copy::copy_file_over;
pub use file_link::{FileLink, is_web_link, parse_file_link};
pub use fork::MergeBack;
pub use fresh_session::is_new_session;
pub use history_import::{
    FoundProject, HistoryHomes, HistoryScan, HistorySource, ImportReport, LeftOut,
};
pub use history_swipe::{
    HistorySwipe, SwipeDirection, SwipePhase, SwipeProgress, is_momentum_tail,
};
pub use html_render::{
    HTML_PREVIEW_TOOL, HTML_RENDER_MAX_HEIGHT, HTML_RENDER_MIN_HEIGHT, HTML_RENDER_TOOL,
    HtmlPreview, HtmlRender, PageEvent, browser_document, content_rules, html_render_of,
    page_event, preview_document, public_proxy_port, visual_document,
};
pub use idle_compaction::{
    COMPACT_COMMAND, IDLE_COMPACTION_DETAIL_KEY, IDLE_COMPACTION_MIN_TOKENS, IdleCheck,
    IdleClaudeChat, IdleCompaction, claude_config_dir, idle_compaction_for,
};
pub use import::{ImportableSession, LIST_TIMEOUT};
pub use interrupted::{InterruptedTurn, continue_prompt};
pub use keep_awake::KeepAwake;
pub use keybindings::{
    KEYBINDINGS_FILE, KeyRule, KeybindingsFile, MAX_KEY_RULES, When, WhenEdit, change_keybindings,
    chord_from_key, key_from_chord, keybindings_text, parse_keybindings, read_rule, rule_entry,
};
pub use layout::WorktreeLayout;
pub use licenses::{Notice, Notices, open_source_notices};
pub use limit_sources::{
    LimitSource, LimitSourceKind, ResetCredits, ResetOption, SourceAccount, SourceReading,
    reorders_text,
};
pub use limits::{LimitHit, limit_hit, resume_at};
pub use linked::LinkedItem;
pub use linked_lines::{LinkedLine, LinkedList, LinkedSort, PullSeen};
pub use mcp_server::{MCP_SERVER_ARG, MCP_SERVER_NAME, serve_mcp, serve_mcp_as};
pub use memory::{ContextPreamble, UsedMemory};
pub use mentionable::{rank_chats, rank_models, rank_projects, rank_pulls};
pub use merged::MergedCleanup;
pub use multitask::{
    MAX_SUBTASKS, MIN_SUBTASKS, SUBTASKS_FENCE, Subtask, multitask_goal, multitask_prompt,
    parse_subtasks, subtask_prompt,
};
pub use perihelion_acp::processes::{Process, child_processes, stop_process};
pub use perihelion_store::{SavedComposerDraft, SavedFile, SearchHit};
pub use perihelion_store::{Subagent, SubagentStatus};
pub use permission_modes::{
    ModeStanding, ToolChange, acp_mode_for, folder_check_applies, mode_permission, mode_standing,
};
pub use permission_rules::{
    PermissionRule, RequestSubject, RuleAction, RuleError, RuleMatch, decide_permission,
    glob_matches, is_compound_command, parse_permission_rules,
};
pub use preview::{
    default_preview_url, expand_vars, find_local_url, local_endpoint, normalize_address, same_page,
};
pub use processes::ProcessOwner;
pub use project_actions::{
    ActionIcon, MAX_ACTION_ID, MAX_ACTIONS, ProjectAction, action_of_command, importable,
    put_action,
};
pub use project_defaults::{ProjectChatDefault, ProjectDefaults, ProjectShell};
pub use project_meta::{ProjectIcon, ProjectMeta};
pub use projects::{NewProject, default_clone_destination, expand_home, project_folder_name};
pub use provider_usage::{ProviderUsage, UsageAmount, UsageWindow, limits_cli};
pub use questions::{
    AnswerFiles, QuestionEntry, QuestionRecord, QuestionState, answers_with_files, message_answer,
};
pub use recent_threads::{
    Switcher, SwitcherEvent, SwitcherResult, recent_thread_list, record_visit, switcher_key,
};
pub use recorder::{
    ItemChange, PendingPermission, PendingQuestion, QuestionOutcome, SUBAGENT_DETAIL,
    SUBAGENT_REPORT, TurnRecorder,
};
pub use registry::{
    ACP_REGISTRY_URL, AGENT_SIGN_IN_TIMEOUT, AcpRegistry, BinaryTarget, Distribution,
    InstallMethod, PackageDistribution, REGISTRY_PROVIDER_PREFIX, RegistryAgent, RegistryEntry,
    RegistryInstall, RegistryListing, built_in_preset, current_target, parse_registry,
    registry_provider_id, safe_auth_env,
};
pub use repos::{LinkedRepo, ThreadRepo, repos_note};
pub use reset_credits::{ResetDone, ResetOutcome, ResetTarget};
pub use resource_history::{
    RESOURCE_WINDOWS, ResourceBucket, ResourceHistory, ResourceProcess, ResourceWindow,
};
pub use resume::RESTORE_TIMEOUT;
pub use review_feedback::{FeedbackBatch, review_prompt};
pub use rewind::Rewind;
pub use row_layout::{
    RowForm, RowItem, RowLayout, RowLine, RowPlace, RowToken, ShownLines, StoredRowLayout,
    row_layout_problem,
};
pub use runs::{ListedRun, RUNS_LISTED};
pub use schedule::{
    Schedule, WEEKDAY_NAMES, WorkflowSchedule, local_now, local_time_text, relative_due,
    time_zone_name,
};
pub use scheduled_tasks::{
    RunState, ScheduledTask, TaskAgent, TaskDelivery, TaskDestination, TaskRun, TaskWorkspace,
};
pub use scratch::SCRATCH_PROJECT_NAME;
pub use servers::{Server, listening_servers};
pub use settings::{
    AppSettings, BrowserAppearance, BrowserLinkTarget, BrowserSearchEngine, ChatWidth,
    CustomProviderConfig, CustomThemeColors, DiffColors, DiffLayout, DiffView, DiffViewScope,
    FileViewSettings, HtmlPreviewWidth, InstanceSettings, InteractionMode, McpOauthClient,
    McpServerConfig, PowerProfile, ProjectOrder, ProviderOverride, QuitShortcut, RuntimeMode,
    SendShortcut, SettleMark, StreamingMode, TimeFormat, UpdateTrack, WORKFLOW_ARGS,
    WorkflowConfig, current_theme_id, is_settled, match_workflow, merge_settings,
    normalize_trigger, workflows_matching,
};
pub use ship::{
    MAX_CONFLICT_ROUNDS, MAX_FEEDBACK_ROUNDS, MAX_SHIP_FIXES, ShipState, ShipStep, waits_on_checks,
};
pub use side_chat::{
    SIDE_CHAT_RULES, SideGate, side_chat_allows, side_chat_gate, side_chat_mode,
    side_chat_permission,
};
pub use sidebar::{Placement, SidebarList, order_key};
pub use snapshots::{SnapShortcut, SnapShotSettings, SnapSound};
pub use snooze::{
    MAX_SNOOZE_PRESET_MINUTES, MAX_SNOOZE_PRESETS, SnoozeDay, SnoozeMark, SnoozePreset,
    SnoozePresetSetting, clock_time, default_snooze_presets, next_snooze_preset,
    parse_snooze_until, preview_snooze_presets, same_snooze_presets, snooze_presets,
    sort_snooze_presets, wake_label,
};
pub use spec::{
    SPEC_DIR, SpecInfo, list_specs, parse_tasks, spec_path, spec_prompt, spec_slug,
    spec_task_prompt,
};
pub use spotlight::Spotlight;
pub use stash::{STASH_LIMIT, StashedFile, StashedPrompt};
pub use static_svg::svg_to_png;
pub use task_clock::{PreparedRun, RUNS_KEPT, TaskDispatch};
pub use text_generation::{
    BranchNaming, FALLBACK_TIMEOUT, GeneratorKind, TextGenerationSettings, TextGenerator,
    TextModel, WRITE_TIMEOUT, WritingStyle, WrittenBranch,
};
pub use theme_color::{
    ThemeColors, default_theme_colors, luminance_of, mix_oklab, normalize_color, readable_color,
    update_theme_color, vivid_theme_colors,
};
pub use theme_file::{
    BACKGROUND_MAX_BYTES, CustomTheme, ImportedTheme, PERIHELION_THEME_ROLES, SyntaxStyle,
    THEME_FILE_MAX_BYTES, ThemeSyntax, parse_theme_import, read_theme_file, theme_id_from_name,
    unique_theme_name,
};
pub use theme_palettes::{
    EMBER_DARK, EMBER_LIGHT, GROVE_DARK, GROVE_LIGHT, IRIS_DARK, IRIS_LIGHT, OCEAN_DARK,
    OCEAN_LIGHT, ORCHID_DARK, ORCHID_LIGHT, STANDARD_DARK, STANDARD_LIGHT, THEME_COLOR_ROLES,
};
pub use theme_tools::theme_guide;
pub use thread_groups::{ThreadGroup, thread_group_name};
pub use threads::{Isolation, ThreadReadChunk, ThreadView};
pub use tool_approvals::{ApprovedTracker, McpRequest, ToolApproval};
pub use tool_calls::{ToolCallVisibility, hidden_items};
pub use tool_pruning::{PrunePass, PruneReport};
pub use tour::tour_prompt;
pub use triage::{
    TRIAGE_AGENTS, TRIAGE_PLAYBOOK_NAME, TriageAgent, triage_prompt, write_terminal_playbook,
};
pub use turn::{TurnPlan, UserMessageContext};
pub use turn_changes::RepoTurnChanges;
pub use watch::{WATCH_FAILURE_LIMIT, WATCH_WAKE_LIMIT, WatchWake};
pub use window_state::{SavedWindow, clamp_zoom_steps, zoom_factor};
pub use workspace_choice::{MadeWorkspace, WorkspaceChoice};
pub use worktree_setup::{
    PORT_BLOCK, PROJECT_CONFIG_FILE, ProjectConfig, ProjectScripts, WorktreeScripts,
    copy_into_worktree,
};
pub use worktree_tools::MovedChat;

/// Offline, text-only history archive operations used by the desktop CLI.
pub use perihelion_store::{database_path, health_read_only, history_backup, is_there};
pub use usage::{
    CostByType, DEFAULT_RETENTION_DAYS, ModelFilter, ModelPrice, ModelSelector, ModelTotals,
    Period, ProviderTotals, RateTable, Record as UsageRecord, Savings, SourceState, Speed, Tokens,
    UsageData, UsageProvider, UsageRange, UsageReport, UsageScan, UsageSettings, UsageSource,
    UsageTotals, format_percent, format_tokens, format_usd, usage_report,
};
