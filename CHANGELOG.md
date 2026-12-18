# Changelog

All notable changes to Tempa are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Update from base with the agent resolving conflicts: `/update` or Update branch in the pull request panel merges the base branch (the pull request's base, else the default branch, fetched from `origin` when there is one) into a worktree chat's branch. A clean merge is committed; when it conflicts, the merge stays in progress and the chat's agent gets the conflicted files with instructions to resolve every conflict keeping both sides' intent, run the tests and commit the merge. Ship it does the same when GitHub reports the pull request conflicts (at most 3 rounds), finishes a merge the agent resolved but didn't commit, and stops if conflict markers are left.
- Review comments in the chat: the pull request panel lists the open review comments on a chat's own pull request (unresolved inline threads with their file and line, review summaries and conversation comments, read through `gh api graphql`). "Send to agent" sends the ones not sent yet to the chat's agent, quoted as feedback to weigh, not orders. An opt-in "Auto-send" switch for chats with a worktree of their own sends new comments from the repository's team (owners, members, collaborators and bots) on its own, checked every 2 minutes while the app is open; comments from other people wait for Send to agent. Ship it now sends review comments from the team to the agent before it merges (at most 5 rounds), and after the agent works on requested changes it waits for the reviewer instead of stopping. GitHub only.
- Ship it: `/ship` or the Ship it button in the pull request panel takes a worktree chat from done to merged. Tempa commits what the agent left, pushes the branch, opens a pull request (titled after the chat, listing its commits), marks a draft ready, sends failing checks to the chat's agent (at most 3 times; a fix that leaves the same checks failing stops it) and squash-merges once the checks pass and no review blocks it. It waits for a required approval, and stops and tells you on merge conflicts, requested changes, a closed PR or a failed push. Tempa looks every 20 seconds while the app is open; `/ship stop` or Stop shipping ends it. GitHub only, through `gh`.
- Side chat (`/btw`): `/btw <question>`, `Cmd+;` (`Ctrl+;` elsewhere) or the speech-bubble button in the title bar opens a panel beside the chat for a quick question about the thread while its agent keeps working. A separate agent process answers from the thread so far, the running turn included, plus the project's rules and memories. It is read-only (file writes refused, a plan or read-only mode, and every permission but reading turned down), and nothing it says is stored or added to the thread. Follow-ups go to the same side session; the panel's close button ends it.
- PR watch with CI auto-fix: the CI Checks of a thread's own pull request get a "Fix with agent" button that sends the failing GitHub Actions logs (trimmed, via `gh run view --log-failed`) to the thread's agent, and an opt-in "Auto-fix" switch for threads with a worktree of their own. With auto-fix on, Tempa looks at the PR every 2 minutes while the app is open and, once every check has finished and one failed, sends the logs to that thread with the agent it last used: once per push, at most 3 times in a row until CI passes again. Skipped on the battery saver profile.
- Start a thread from an issue: the pull request panel has an Issues tab listing the open GitHub or GitLab issues; "Start thread" creates a thread titled `#<number> <title>` and sends it the issue.
- Scheduled workflows: a workflow can repeat `every 30m`, `daily 09:00` or `weekdays 09:00` (local time) while Tempa is open. Each run starts a new thread in the workflow's project and sends its prompt; runs missed while the app was closed or asleep are not made up, and runs that come due while Settings or another panel is open wait until you are back in the chat.
- The agent process also gets the thread's `TEMPA_PORT` and other `TEMPA_*` variables, so dev servers it starts use the worktree's own ports, and threads started by a workflow run the setup script on a "Setup" tab like new chats do.
- Ready-to-run worktrees from a per-project `tempa.json`: a setup script runs on a "Setup" terminal tab when a worktree is created, a title-bar Run/Stop button drives the run script on a "Run" tab, configured git-ignored files (such as `.env*`) are copied into new worktrees, and each working directory gets a stable block of 10 ports exposed as `TEMPA_PORT` together with `TEMPA_ROOT_PATH`, `TEMPA_WORKSPACE_PATH`, `TEMPA_WORKSPACE_NAME` and `TEMPA_BRANCH`.
- Tempa-owned provider accounts for Claude Code and Antigravity: Tempa signs in through the vendor CLI into its own private config home per account (`CLAUDE_CONFIG_DIR`, `--gemini-dir`), so the login in the user's terminal is never used, signed out or changed. Several accounts per provider, one in use at a time; add, sign in, switch, sign out and remove from Settings → Providers.
- Best-of-N across agents: `/compare <task>` (or the sparkles button in the title bar) sends one task to 2 to 4 installed agents at once, each in a fresh worktree and branch of its own. The Review panel shows a card per agent with its status and the size of its changes; "Use this result" keeps one and archives the other attempts, whose worktrees and branches stay on disk.
- Reliability and safety: subprocess timeouts with process-group cleanup in `tempa-git`, backend protected-branch commit guards, interrupted `InProgress` item recovery, automatic checkpoint pruning, corrupt settings JSON backup, and ACP `PromptBlock::Image` with capability negotiation plus MCP `env` forwarding.
- Native macOS menu bar, global root-level notice toast, ACP error surfacing, file drag-and-drop into composer, and new slash commands (`/model`, `/agent`, `/rename`, `/clear`, `/export`).
- ACP session resume: when an agent is restarted (the app reopened, the agent crashed or stopped), Tempa brings the thread's native session back with `session/resume`, or `session/load` when that is all the agent offers, and hands it the enabled MCP servers, instead of sending the whole thread again. The replayed history of `session/load` is dropped, not recorded twice; an agent that supports neither, or no longer knows the session, gets a new session and the full handoff as before.
- ReviewView per-file staging/unstaging, staged commits, and checkpoint diff scope; File Explorer New Folder, Rename, and Delete; PR panel inline comments and squash-merge; Device panel Android AVD detection/boot and screenshot cleanup; Terminal Clear/Restart; Memory search filter; async Command Palette search over messages and memories; notification sounds, power profiles, and thread snoozing.
- macOS packaging: `scripts/bundle-macos.sh` reads the version from `Cargo.toml`, validates `Info.plist` with `plutil -lint`, optionally code-signs via `CODESIGN_IDENTITY`, and builds `Tempa-<version>-<arch>.dmg` with a SHA-256 checksum.
- Release workflow that builds the DMG on version tags and publishes it to GitHub Releases.

### Changed
- Chat layout: the user's messages sit on the right as bubbles (at most 85% wide) while agent replies keep the full column; the composer's controls fit one row (attach, agent, model and effort on the left; a Plan toggle, the permission picker and Send on the right), with the branch and context use moved to a small status line under the box; the permission card and start screen use the same shield icon and left-aligned layout.
- Split `workspace` and `settings_view` into focused submodules for maintainability.
- CI runs `cargo clippy` and `cargo test` with `--locked`.

## [0.1.0]

### Added
- Native Rust + GPUI desktop workspace for AI coding agents.
- Agent connections over ACP with permission prompts, model and mode selection.
- Isolated git worktrees per thread, checkpoints, and review/commit flow.
- Persistent local store for projects, threads, runs, and search.
- Repo-map memory and rule-file loading for agent context.
- Integrated terminal, file explorer, preview, device, and pull-request panels.
- Themes, settings, and onboarding.
