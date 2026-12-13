# Tempa

A local-first AI coding workspace built in **Rust** with **Zed's GPUI** (`gpui-kit`), inspired by T3 Code.

## Features

- **Multi-Provider & Multi-Model ACP Support** (`tempa-acp`, `tempa-engine`)
  - Built-in ACP presets: Antigravity (`agy acp`), Claude Code, OpenCode (`opencode acp`), Codex, Gemini CLI (`gemini --acp`), Kiro, Cursor, Fx, Pi, plus bundled offline demo agents (`tempa-mock-agent`).
  - Dynamic ACP v1 session configuration (`models`, `modes`, `configOptions`) with live `session/set_model`, `session/set_mode`, and `session/set_config_option` (e.g. `thought_level`, `effort`, `agent`, `variant`).
  - Add custom ACP providers directly from **Settings → Providers**.
  - Portable cross-provider & cross-model context handoff (`tempa-handoff`) when switching agents mid-thread.
- **Runtime & Interaction Modes**
  - Runtime modes: `Approval`, `Auto-edits`, `Auto`, `Full access`.
  - Interaction modes: `Default`, `Plan`.
- **Git, Worktrees, Diff Review & PRs** (`tempa-git`)
  - Per-thread git worktree isolation (or project root), shadow checkpoints with restore, fork & merge-back.
  - Branch picker (local & remote branches with ahead/behind counts), safe push, and GitHub (`gh`) / GitLab (`glab`) PR/MR detection.
  - Unified & Split diff review with per-hunk / per-file revert, commit all, and push.
- **Zed-Inspired Workspace UI** (`tempa-desktop`)
  - **File Explorer** (`Cmd+B`): collapsible tree, git change badges, search, read-only code preview with line numbers, and `@file` mention into chat.
  - **Command Palette & Global Search** (`Cmd+K`): FTS5 search over all threads and messages plus quick commands.
  - **Shared Memory**: code-anchored project memory with AST staleness tracking (`tempa-memory`).
  - **Multi-Tab Terminal Drawer** (`Cmd+J`): integrated PTY shells per working directory (`tempa-terminal`).
  - **Settings & Zed Theme Presets** (`Cmd+,`): Tempa Neutral, Zed One Dark, Tokyo Night, Catppuccin Mocha, Gruvbox Dark, Solarized Light.

## Workspace Crates

| Crate | Purpose |
|---|---|
| `tempa-core` | Shared domain types (projects, threads, runs, items, sessions, handoffs, memories) |
| `tempa-acp` | Agent Client Protocol (ACP v1) stdio client, provider presets, and `tempa-mock-agent` |
| `tempa-store` | SQLite persistence (WAL mode, FTS5 full-text search, `kv` settings) |
| `tempa-git` | Git worktrees, diffs, hunk revert, checkpoints, branches, staging/commit/push, PR/MR |
| `tempa-handoff` | Budgeted cross-provider conversation handoff |
| `tempa-memory` | Tree-sitter anchored project memory & repo map |
| `tempa-terminal` | PTY + VT100 terminal emulator |
| `tempa-engine` | UI-independent orchestration layer |
| `tempa-desktop` | Native GPUI desktop application (`tempa`) |

## Build & Run

```bash
# Run the desktop app (dev build)
cargo run --bin tempa

# Run release build
cargo run --release --bin tempa

# Run full workspace test suite
cargo test --workspace
```

Environment variables:
- `TEMPA_DATA_DIR`: override database & worktree directory (default: `~/Library/Application Support/Tempa` on macOS).
- `TEMPA_THEME`: force `dark` or `light` mode at startup.
