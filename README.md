<p align="center">
  <img src="crates/perihelion-desktop/assets/logo.png" alt="Perihelion Logo" width="112" height="112" />
</p>

<h1 align="center">Perihelion</h1>

<p align="center">
  <strong>A local-first, native Rust AI coding workspace built on GPUI.</strong>
</p>

<p align="center">
  Multi-agent ACP orchestration · Isolated Git worktrees · Portable context handoff · Code-anchored memory · Built-in terminal &amp; diff review
</p>

---

## What is Perihelion?

**Perihelion** (the point of an orbit nearest to its sun) is a fast, native desktop workspace for building software alongside AI coding agents. Until December 2026 it was called Tempa.

Instead of wrapping a browser engine or locking you into a single model vendor, Perihelion is written end-to-end in **Rust** with GPU-accelerated **GPUI** rendering and speaks the open **Agent Client Protocol (ACP)** over stdio. Your projects, thread history, memories, checkpoints, and settings stay **local-first** on your machine in a single SQLite database.

### Core Principles

- **Native Speed, Zero Electron Overhead**: Instant startup, low memory footprint, and smooth 120Hz GPU rendering.
- **Agent-Agnostic by Design**: Connect any ACP-compatible coding agent or add your own custom ACP server—switch agents or models mid-thread without losing context.
- **Safe by Default**: Each thread can run in its own isolated Git worktree with shadow checkpoints, hunk-level revert, protected-branch commit guards, and explicit permission controls.
- **Local-First & Inspectable**: All conversations, FTS5 search indexes, code-anchored memories, and preferences live locally in SQLite (WAL mode).

---

## Features

### Multi-Agent ACP & Portable Handoff
- **Open ACP v1 Client** (`perihelion-acp`): Dynamic discovery and live switching of models, modes, and session config options (`thought_level`, `effort`, `variant`, `agent`), plus automatic forwarding of enabled **MCP servers** on session creation.
- **Custom Providers & Binary Overrides**: Add any custom ACP binary/args or override paths directly in **Settings → Providers**, with an embedded **Interactive Auth Terminal** for CLI login.
- **Project defaults**: Use a project’s **… → Project defaults** menu to set a previously verified named Codex or Claude account, a known model, or the shell for new interactive terminal tabs. Settings stay local. A missing default never sends through another account, and existing chats are unchanged.
- **Named Codex and Claude accounts**: Use **Settings → Providers → Add account** to sign in, then rename or sign out of that profile. Unfinished sign-ins do not become selectable. Antigravity’s existing flow is unchanged; its account isolation is not verified by this feature.
- **Provider CLI updates**: Perihelion checks whether Codex (ChatGPT), Claude Code or Antigravity has a newer release than the installed CLI, not the ACP adapter, model or account. **Settings → Providers** updates them one at a time or all at once with the installer that owns them, or shows the command to copy. Checks are on by default (**Provider update checks** in **Settings → Maintenance**); installing by itself, a day after a release and only while no agent works, is off until you turn it on. Offline or unrecognized versions are shown as unknown, not “up to date”.
  - Sources: [OpenAI Codex CLI](https://developers.openai.com/codex/cli/) (the official npm package), [Claude Code update channels](https://code.claude.com/docs/en/setup#update-claude-code) (stable reference unless a Homebrew latest install is recognized), and [Google Antigravity CLI](https://antigravity.google/docs/cli/reference/) (official macOS architecture manifest).
  - Open the **Upgrade guide**, or **Copy upgrade command** if a newer release and its supported install method are known. Finish active sessions before upgrading. Perihelion does not execute installers, change accounts, or update live provider sessions. Custom launch paths show a guide only. This is independent of ACP Registry updates.
- **Reduced motion**: In **Settings → Appearance → Accessibility**, choose **Follow system** (default) or **Always reduce**. This applies immediately to Perihelion’s motion-aware controls and never changes your operating system preferences.
- **Desktop notifications**: Filter completed, approval-needed, and failed events in **Settings → General → Notifications**, or receive automatic alerts only while Perihelion runs in the background. System alerts are separate from in-app approval prompts.
- **Portable Context Handoff** (`perihelion-handoff`): Switch providers or models mid-conversation with budgeted, lossless history handoff—no summarization drift.
- **Activity Board**: A card marked **View approval request** or **View failure** opens the exact pending prompt or recorded failure in that thread. Opening an event does not approve, retry, or send a queued message.
- **Find in thread**: Press **Cmd+F** (Windows/Linux: **Ctrl+F**) in the chat, or choose **Thread actions → Find in thread**. Search finished user and assistant messages in this conversation without moving your place. Enter / Shift+Enter jumps to the next / previous matching message; Esc returns to your draft.
- **Reply to a message**: Choose **Reply** beneath a completed user or assistant message. Review or cancel the excerpt above the composer; nothing is sent until you send normally. Click the quote on the sent message to return to its source in this chat. If the source is missing, the saved excerpt remains visible without a jump. The draft stays with its chat while Perihelion is open.
- **Reference another chat**: Right-click a chat in the sidebar and choose **Copy other → Thread ID**. Paste the ID on its own in another chat in the same project, preview recent messages, then select and attach only the excerpts you want to share. Attaching does not send a message or grant access to other chats.
- **Provider usage**: Open the chart in the sidebar footer for one overview of account quota. Refresh checks existing verified logins and bound agents only, without starting a model turn or signing in. Units and windows stay separate, and unavailable or old readings are labeled.
- **Preview attachments before sending**: Pick, paste, or drop an image into a draft. Click its thumbnail to inspect it, press Escape to return to the draft, or remove it before sending. For an explicitly added file inside the current checkout, Perihelion can show native PDF pages on macOS, CSV/TSV tables, plain text/code, offline HTML, static SVG, notebook contents and ZIP member names before and after sending. On macOS, verified mono/stereo 16-bit PCM WAV attachments (up to 16 MiB) also play in the preview after you click Play WAV. Markdown and Mermaid attachments show source; other types show file details. Nothing is sent until you send the message.
- **Reopen sent attachments**: Click a file chip on a sent message to use the same read-only viewer. On macOS and Linux, it shows the original contents for supported types only when Perihelion can verify the same chat, checkout, and local file. A missing or changed file, an outside-workspace selection, or an older message without proven attachment details shows preview unavailable. No attachment copies are added to chat history.
- **Inline diagrams in agent replies**: A completed Mermaid fence with a supported flowchart or sequence diagram renders natively in the chat. Unsupported diagrams stay as source, and Copy keeps the original Markdown. Referenced images aren't loaded from paths or URLs.
- **Inline images from agents**: A compatible ACP agent can return PNG or JPEG bytes in its assistant reply. Perihelion shows a bounded, local-only preview, not the original bytes or image metadata. It never opens a linked path or URL. Perihelion keeps up to 12 previews per chat and 64 overall. They aren’t carried to forks or other providers, and aren’t accepted from restored sessions or sessions sent an image as input.
- **Subagent Delegation & Forking**: Fork any thread, delegate parallel subagent tasks (`/delegate`), track child thread status from the parent, and merge work back cleanly.
- **Continue After a Restart**: A turn cut off because Perihelion closed gets a **Continue** card (or `/continue`) that hands the same agent its original request to finish, and **Continue interrupted turns** does it by itself at launch.
- **Agents Managing Chats**: With **Let agents start and message chats** on, Perihelion's MCP server lets an agent start chats in its own project (each in its own worktree by default), send them work, check on them and wait for their replies (`create_chat`, `send_message`, `chat_status`, `wait_for_chat`). The open app runs each queued message once the chat is idle.
- **Runtime & Interaction Modes**: Choose between `Approval`, `Auto-edits` (strictly scoped to verified file edits), `Auto`, and `Full access`, paired with `Default` or `Plan` interaction modes.

### Use multiple ChatGPT accounts with Codex

1. Make sure the [Codex CLI](https://developers.openai.com/codex/cli/) and Node.js (including `npx`) are on your PATH. Open **Settings → Providers → Codex (ChatGPT)** and choose **Refresh** after setup. If you changed PATH while Perihelion was open, restart Perihelion.
2. In **Settings → Providers**, choose **Add account → Codex (ChatGPT) → Sign in with ChatGPT**. Repeat for each login. Device code is optional and must be enabled in your ChatGPT account or workspace. Perihelion gives each named account its own Codex home.
3. In a new chat's agent picker, choose **Codex (Account 1)** or the label of the account you want. The plain **Codex** entry still uses your terminal login.

This connects a ChatGPT account to the Codex agent. It doesn't import your ChatGPT web chats or require an OpenAI API key. [How Codex sign-in works](https://developers.openai.com/codex/auth/).

### Git, Worktrees, Diff Review & Pull Requests
- **Isolated Git Worktrees** (`perihelion-git`): Spin up per-thread worktrees (or work directly in project root) with optional start-from-remote and background auto-fetch.
- **Stacked & Split Diffs**: Compare the whole branch with any base, uncommitted work, one turn or one commit. Every changed file is stacked under a header that folds, with a file tree, find in diff, and switches for whitespace and test files. Each file's **…** menu edits, stages or reverts it. Add **Review Comments** to lines and send them with your next message. Turn on **Git actions** in the panel's **…** menu to commit (with protected-branch guard) and push.
- **Shadow Checkpoints**: Automatic worktree snapshots to restore from the Diff panel's **…** menu.
- **Ready-to-Run Worktrees** (`perihelion.json`): A per-project setup script runs on a **Setup** terminal tab when a new worktree is created, a **Run** row in the thread details card starts (and stops) the run script on a **Run** tab, configured git-ignored files such as `.env` are copied from the main checkout, and every working directory gets its own block of 10 ports (`PERIHELION_PORT`) so several dev servers can run side by side. See [Project scripts](#project-scripts-perihelionjson).
- **Visual Review (macOS)**: Open the worktree's local app in the Browser dock. Click **Capture Before**, make your changes, then click **Capture After** at the same route, viewport size, and zoom. Perihelion shows the two captures side by side and counts changed pixels. Captures stay in memory for this worktree and thread; **Clear** discards both. Perihelion never captures your desktop or sends these images to an agent.
- **Pull Request / Merge Request Panel**: List open PRs/MRs, inspect CI check status, checkout PR branches, open in browser, and create new PRs/MRs via `gh` / `glab`. Send failing CI logs to the thread's agent, or turn on Auto-fix so Perihelion does it whenever CI fails on the thread's PR (GitHub). Start a new thread from an open issue. Review comments on the thread's PR show in the panel and go to the agent with Send to agent, or on their own with Auto-send. Update branch (`/update`) merges the base branch in and hands conflicts to the agent. Ship it (`/ship`) pushes, opens the PR, has the agent fix failing checks, answer review comments and resolve conflicts, and squash-merges when they pass.

### Workspace Ergonomics
- **Diagnostics & Privacy**: In **Settings → Maintenance**, opt in to local operation diagnostics for agent startup, workspace turns, first replies, and approval waits. Each sample keeps a coarse timing bucket, its outcome and the minute it ended, on this computer, for up to seven days (896 KiB max). Preview the redacted aggregate, copy it, save it locally, or clear the data. Perihelion never uploads diagnostics. Chat history and existing troubleshooting logs are not included in this summary.
- **Keyboard shortcuts** — Settings → Keybindings lists every shortcut by topic, with search by name or key. Click a key to record a new Cmd/Ctrl combination; its … menu unassigns or resets it. Changes apply without restarting; typing, terminal input, and approval controls retain their own keys.
- **Sidebar**: Resizable and collapsible (`Cmd+B`). Every chat is a card with its project, branch, agent and status (working, approval, done, failed), newest first. Filter it to one project, pin chats, snooze them, or settle the ones you are done with; quiet chats settle by themselves after 7 days and come back when something happens in them. Running chats collect in a **Working** section. **Settings → General → Sidebar** switches to project folders, compact cards, or turns the Working section off, and **Settings → Threads → Auto-settle** changes or stops the settling.
- **Side Chat (`/btw`)**: Ask a quick question about a thread while its agent keeps working (`/btw <question>` or `Cmd+;`). A separate, read-only agent answers from the thread so far, the running turn included, in a panel beside the chat; nothing it says is added to the thread.
- **Composer**: `/` slash command menu, file attachments (`@"path"`), model favorites (`★`), per-thread draft persistence, follow-up message queue while a turn runs, and smart empty-chat reuse.
- **Panel beside the chat** (`Cmd+Option+B`): tabs for the browser, terminal, files, changes, pull request, devices, subagents and side chat, kept per chat. `Cmd+T` opens another tab, `Cmd+Option+E` lets the panel fill the window.
- **File Explorer & Rich Preview**: Async directory tree (`Cmd+\`) with git status badges, inline file creation, `@file` mention, and a dedicated **Rich Preview** panel for Images (with zoom/Fit/100%), Markdown (Rendered/Source), HTML, offline basic Mermaid flowcharts and sequence diagrams (click a diagram in Files or chat to zoom, fit, or pan without moving the transcript), Documents, read-only CSV/TSV tables, and static Jupyter cells with saved plain-text output. It can also rasterize static SVG shapes and list ZIP directory metadata without opening members. The notebook preview never runs cells or renders notebook HTML. On macOS, PDFs open page by page in the panel (up to 64 MiB); audio and video files have a **Play in Perihelion** sheet with native playback controls. Files requiring an unavailable codec, external media references, or a PDF password show an explanation instead.
  - Mermaid Rich Preview draws `flowchart`/`graph` (`TD`/`TB`, `BT`, `LR`, `RL`) locally with basic box/rounded/stadium/decision/circle nodes, solid or dashed arrows, plain links, and plain-text labels. Limits: 16 KiB, 36 nodes, 64 links, labels up to 64 (node) or 24 (link) characters, and a 4,096 px logical layout edge. Basic sequence diagrams show up to 12 participants/actors with aliases, ordered messages and self-messages, and notes over one or two participants. They support solid/dotted lines with or without arrowheads, with a 64-event and 64-character message/label limit; the same 16 KiB and 4,096 px canvas limits apply. Sequence groups, activations, advanced arrows, and other diagram types (including class, state, ER, and Gantt) and syntax like subgraphs, themes/styles, frontmatter, directives, images, hyperlinks, and click actions are source-only. No browser, network, or Mermaid JavaScript is used.
- **Offline HTML preview**: In Files, select an HTML file and choose **Rich Preview** for native headings, text, lists, quotes, code blocks and simple table rows. It does not execute scripts, apply CSS, load media or follow links. Preview limits are 128 KiB of input and up to 240 rendered blocks.
- **Multi-Tab Terminal Drawer**: Native PTY + VT100 terminal (`Cmd+J`), vertically resizable with multiple tabs per working directory.
- **Device Panel**: Detect iOS Simulators and Android devices/emulators, boot simulators, capture live screenshots directly inside Perihelion, and attach them to chat.
- **Shared Code-Anchored Memory** (`perihelion-memory`): Store project rules and architectural notes anchored to tree-sitter AST symbols—Perihelion automatically flags stale memories when the underlying code changes.
- **Command Palette & Global Search** (`Cmd+K`): Instant FTS5 search across all threads and messages plus quick workspace commands and workflow triggers.
- **Themes, Typography & First-Run Onboarding**: A Welcome page that installs and signs in agents and brings in projects with their conversations, 13 built-in themes, custom hex color overrides, and live font/layout controls.

---

## Architecture

Perihelion is structured as a modular Cargo workspace:

```text
perihelion
├── crates/perihelion-core       # Domain model (projects, threads, runs, items, sessions, handoffs, memories)
├── crates/perihelion-acp        # ACP v1 stdio client, presets, MCP forwarding, and offline mock agent
├── crates/perihelion-store      # SQLite persistence (WAL, FTS5 full-text search, kv settings)
├── crates/perihelion-git        # Git worktrees, diffs, hunk revert, checkpoints, branches, staging, PR/MR
├── crates/perihelion-handoff    # Budgeted cross-provider conversation handoff engine
├── crates/perihelion-memory     # Tree-sitter AST code-anchored memory & repository map
├── crates/perihelion-terminal   # PTY + VT100 terminal emulator
├── crates/perihelion-engine     # UI-independent orchestration, settings, storage & workflow engine
└── crates/perihelion-desktop    # Native GPUI desktop application
```

---

## Keyboard Shortcuts

| Shortcut (macOS) | Shortcut (Linux/Win) | Action |
|---|---|---|
| `Cmd+F` | `Ctrl+F` | Find messages in the active chat |
| `Cmd+N` | `Ctrl+N` | New chat (reuses existing empty chat) |
| `Cmd+K` | `Ctrl+K` | Command Palette & Global Search |
| `Cmd+B` | `Ctrl+B` | Toggle Sidebar |
| `Cmd+Option+B` | `Ctrl+Alt+B` | Toggle the panel beside the chat |
| `Cmd+Option+E` | `Ctrl+Alt+E` | Maximize or restore the panel |
| `Cmd+T` / `Cmd+W` | `Ctrl+T` / `Ctrl+W` | Open / close a tab of the panel |
| `Cmd+D` | `Ctrl+D` | Toggle the changes |
| `Cmd+\` | `Ctrl+\` | Toggle File Explorer |
| `Cmd+J` | `Ctrl+J` | Toggle Multi-Tab Terminal |
| `Cmd+Shift+J` | `Ctrl+Shift+J` | Toggle Browser |
| `Cmd+Shift+B` | `Ctrl+Shift+B` | Toggle Thread Details |
| `Cmd+;` | `Ctrl+;` | Show / hide the side chat (`/btw`) |
| `Cmd+,` | `Ctrl+,` | Open Settings |
| `Cmd+Option+Shift+A` | `Ctrl+Alt+Shift+A` | Cycle System / Light / Dark |
| `Cmd+Q` | `Ctrl+Q` | Quit (supports Double-Press guard) |

---

## Getting Started

### Platform support

| Platform | What the project verifies and ships |
|---|---|
| macOS | Desktop builds and workspace tests run on the macOS 15 GitHub runner. Releases build a native-architecture DMG on that runner, not a universal binary. The bundle declares macOS 13.0 as its minimum; this does not mean that macOS 13, macOS 14, or Intel Macs are covered by CI. |
| Linux | The code includes Linux paths for some features, but Linux desktop builds are not covered by CI and there is no official package. Treat source builds as experimental. |
| Windows | The code includes Windows paths for some features, but Windows desktop builds are not covered by CI and there is no official package. Treat source builds as experimental. |

Existing platform-specific shortcuts and code do not imply feature parity. The embedded browser and visual review, native PDF and media viewers, and iOS Simulator integration use macOS-specific components. Away from macOS, the Browser action opens the default browser instead.

### Prerequisites

- **Rust** toolchain (see [`rust-toolchain.toml`](rust-toolchain.toml))
- **macOS** for the documented bundle workflow (see [platform support](#platform-support))
- **Git** installed on `PATH`
- Optional: any ACP-compatible CLI agent on `PATH`, plus `gh` / `glab` for PR/MR workflows

### Build & Run

```bash
# Development build & run
cargo run --bin perihelion

# Optimized release build
cargo build --release --bin perihelion --bin perihelion-mock-agent

# Package native macOS Perihelion.app bundle (includes AppIcon.icns)
./scripts/bundle-macos.sh
open target/release/bundle/Perihelion.app
```

### First launch

The Welcome page has everything on one screen:

1. **Agents** shows which agent CLIs are ready. **Set up** installs one or signs you in; **Set up all** goes through the rest.
2. **Projects** lists folders from the histories of Claude Code, Codex and Pi. Tick the ones to bring in, with their conversations.
3. **Start** opens Perihelion. **Skip setup**, **Open a project…** and **Try offline demo** work too, and **Access and approvals** is optional.

Open the page again from the Help menu, the command palette or **Settings → About → Welcome page**.

### Run Tests & Lints

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

macOS CI also checks the unsigned debug app bundle and starts its MCP helper using a disposable data directory. This smoke test does not launch the desktop UI or test DMG installation or notarization.

### Local chat history backup

Use the `perihelion` executable (inside `Perihelion.app/Contents/MacOS/` on macOS) to export or review a local, versioned JSON file:

```bash
perihelion history-export --include-private-text NEW.json
perihelion history-inspect NEW.json
perihelion history-restore NEW.json NEW_PROFILE_DIRECTORY
```

The export is **unencrypted** and contains project names, chat titles and completed user/assistant text, which may contain secrets typed into chat. It reads the current `PERIHELION_DATA_DIR` (or the default profile) without starting Perihelion, using one live SQLite read snapshot. It does not include provider sessions, account credentials, settings, runs, reasoning, tool records, reply links, attachment metadata or bytes, logs, or Git worktrees. Individual messages over 256 KiB or archives over 16 MiB are rejected, never truncated. Keep exports somewhere private.

Inspect prints counts, not message contents. Restore only creates a **new**, separate profile outside the current and default profiles; it won't replace a file or directory. Projects point to empty local folders inside that profile, not to the old checkouts. Restored chats are archived and no app or agent launches during the operation. Inspection and restore are offline. A later manual desktop launch would run normal startup; do not open an untrusted archive in the desktop or replace your original database. The restore is for reading history, not resuming old agent sessions.

### Environment Variables

| Variable | Description |
|---|---|
| `PERIHELION_DATA_DIR` | Override the data directory. The default is `$HOME/Library/Application Support/Perihelion` on macOS and `$HOME/.local/share/perihelion` elsewhere. If `HOME` is unset, Perihelion uses the system temporary directory as the base. Secrets of a data directory in `/tmp` or `/var/folders` are kept in memory only. A folder with chats from when the app was called Tempa (`Tempa`, `tempa`) is used where it is. |
| `PERIHELION_THEME` | Force `dark` or `light` color mode on startup |

### Project scripts (`perihelion.json`)

Put a `perihelion.json` in the project root (it can be committed and shared with your team):

```json
{
  "scripts": {
    "setup": "npm install",
    "run": "PORT=$PERIHELION_PORT npm run dev"
  },
  "copyFiles": [".env*", "apps/web/.env.local"]
}
```

- `scripts.setup` runs once in each new worktree, on a **Setup** terminal tab (also for threads started by a workflow).
- `scripts.run` is started and stopped with the **Run** button; it runs on a **Run** tab.
- `scripts.check` verifies the thread’s checkout after you allow project scripts. **Run check** runs it on demand; supported Flutter/Dart diagnostics open at their line and column in Files. Try the [Flutter/Dart check fixture](examples/flutter-check/).
- `copyFiles` lists paths relative to the project root (files or folders, `*` allowed in the last part) that are copied into each new worktree. Existing files are never overwritten.

Scripts run through your login shell (`$SHELL -l -c`) in the thread's working directory. Scripts, new terminal tabs and the agent itself get (a variable of the same name in the provider's own settings wins):

| Variable | Value |
|---|---|
| `PERIHELION_PORT` | First of 10 ports reserved for this working directory (from 50000 up), stable across restarts |
| `PERIHELION_ROOT_PATH` | The project's main checkout |
| `PERIHELION_WORKSPACE_PATH` | The thread's working directory (its worktree) |
| `PERIHELION_WORKSPACE_NAME` | That directory's name |
| `PERIHELION_BRANCH` | The thread's branch, when it has one |

A `tempa.json` from when the app was called Tempa works as long as there is no `perihelion.json` beside it, and its scripts find the same values under `TEMPA_PORT` and so on.

---

### Recover drafts after closing Perihelion

Enable **Settings → Chat → Recover unsent drafts** to keep the current composer text and same-thread reply for each chat on this device. A recovered draft opens for editing and is never sent on its own. Attach files and cross-chat references again after reopening; queued follow-ups are not recovered. Turning this off clears the copies saved for recovery, without deleting chat history or changing the editor you have open.

## Contributing

Contributions are welcome! Please read [`CONTRIBUTING.md`](CONTRIBUTING.md) before opening a pull request.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
