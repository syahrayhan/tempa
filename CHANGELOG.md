# Changelog

All notable changes to Tempa are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Tempa-owned provider accounts for Claude Code and Antigravity: Tempa signs in through the vendor CLI into its own private config home per account (`CLAUDE_CONFIG_DIR`, `--gemini-dir`), so the login in the user's terminal is never used, signed out or changed. Several accounts per provider, one in use at a time; add, sign in, switch, sign out and remove from Settings → Providers.
- Reliability and safety: subprocess timeouts with process-group cleanup in `tempa-git`, backend protected-branch commit guards, interrupted `InProgress` item recovery, automatic checkpoint pruning, corrupt settings JSON backup, and ACP `PromptBlock::Image` with capability negotiation plus MCP `env` forwarding.
- Native macOS menu bar, global root-level notice toast, ACP error surfacing, file drag-and-drop into composer, and new slash commands (`/model`, `/agent`, `/rename`, `/clear`, `/export`).
- ReviewView per-file staging/unstaging, staged commits, and checkpoint diff scope; File Explorer New Folder, Rename, and Delete; PR panel inline comments and squash-merge; Device panel Android AVD detection/boot and screenshot cleanup; Terminal Clear/Restart; Memory search filter; async Command Palette search over messages and memories; notification sounds, power profiles, and thread snoozing.
- macOS packaging: `scripts/bundle-macos.sh` reads the version from `Cargo.toml`, validates `Info.plist` with `plutil -lint`, optionally code-signs via `CODESIGN_IDENTITY`, and builds `Tempa-<version>-<arch>.dmg` with a SHA-256 checksum.
- Release workflow that builds the DMG on version tags and publishes it to GitHub Releases.

### Changed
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
