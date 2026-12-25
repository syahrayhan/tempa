# Changelog

All notable changes to Tempa are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Code is coloured by its language: in replies, in diffs and in the file editor, for about 200 languages. A theme you import brings its own code colours.
- Code blocks in replies show their language or file name, copy with one click, and run a one-line shell command in the chat's terminal.
- "Go to file" (`Cmd+P`) opens a file of the chat's folder by name, and "Search project contents" (`Cmd+Shift+F`) searches the text of its files, with case, whole word and regular expression switches. Both leave out what git ignores.
- The command palette ranks what you type over actions, chats, projects and settings, and opens its lists, such as projects and themes, inside it.
- Recent-thread switcher: tap for the previous chat, or hold `Ctrl` to pick from the list. It has no shortcut by default; record `Ctrl+Tab` for it under Settings → Keybindings.
- Settings → Threads → Snooze options: change what every snooze menu offers.
- Settings → General → Navigation entries hides sidebar links. "Open Usage" is in the command palette.
- Swipe two fingers sideways to go back and forward (macOS).
- Each provider account can have an accent color, shown as a dot on its icon.
- Settings → Maintenance: keep the computer awake while agents work, and background activity profiles that pause Tempa's own checks when the screen is locked, in low power mode or on battery.
- Storage cleanup removes worktrees by your rules (with deleted chats, merged, inactive, settled or unchanged) and old browser files and logs, or at once with "Delete now", and reports what it removed, kept and why. It keeps anything git would lose: uncommitted or hidden edits, unfinished git steps, commits on no branch, nested repositories, submodules and locked worktrees, and never touches a folder in use.
- The next message in a chat whose worktree was cleaned up makes the worktree again.
- A list of the processes Tempa started, with their memory and a Stop button.
- An Archive page with search, restore and delete, and the licenses of the open source software Tempa uses.
- Each chat keeps its own permission mode: Supervised, Auto-accept edits, Auto or Full access. The picker (`Cmd+Shift+A`, `Ctrl+Shift+A` elsewhere) changes only that chat, and a message goes out only when the agent confirms the mode.
- "Always allow in this project" for Tempa's own tools, with a list in Settings → Tools to take each back.
- Titles of new chats, names of new worktree branches, commit messages and pull request text are written for you, by the chat's own agent (Claude Code or Codex, run without tools), a model you pick, or an API you add under Settings → Providers → Text generators. Text goes only to the provider you chose, and the content of files that look like they hold secrets is left out.
- "Generate" in the commit bar and in the pull request form. Commit with an empty box writes the message first, and takes the chat's title when none can be written in a minute. "Regenerate title" is in a chat's menu.
- Settings for that text: the model and title instructions under Threads, branch names under Worktrees, and the style of commits and pull requests under Source control. Removing a text generator turns off the settings that used it.
- Settings → Providers is now a list of providers beside the picked provider's settings: status, accounts, setup, environment, models and runtime. Add provider holds the local command form and the ACP Registry.
- Providers settings keep each provider's unsaved text, and mark its row.
- Settings → Appearance → Panel animations: let the sidebar, the right panel and the terminal slide in and out over up to 400 ms. The default is off: panels now open and close at once.
- Drag the sidebar's edge far enough in to hide it, and bring it back with the handle at the window's edge. Its width and whether it is hidden are remembered.
- Sidebar rows show running terminals and subagents. Settings → General → Sidebar thread rows → Customize arranges what a row shows on its three lines, with a live preview, by dragging or with the arrow keys.
- The snooze button of a sidebar row opens the times in a menu, and "Discard draft" removes an unsent message from the row, with undo.
- Project folders in the sidebar list their first six chats with "Show more", tell with a dot what is out of sight, and stay folded after a restart.
- New chat asks which project to use when several are open. `Shift`-click, or `Cmd+Shift+N` (`Ctrl+Shift+N` elsewhere), starts in the current project.
- Comments on lines show as chips in the sent message and open to show the text and the lines. Rewinding to a message brings its comments back too.
- Devices: see and control iOS simulators and Android emulators live in the right panel, one tab per device, or float one over the chat. The first use asks before it downloads the device hub.
- Settings → Devices: turn devices on, check installed tools and versions, and pair Android over Wi-Fi.
- A Usage page (`Cmd+U`, `Ctrl+U` elsewhere) with cost, tokens and limits of Claude Code, Codex, OpenCode and Antigravity, by hour or day and by model. Tempa reads an agent's history or limits only after you allow that agent, and removes what it kept when you refuse.
- Your own model prices, "Map to" for models without a price, hidden models, and how long usage history is kept.
- Limits for Claude Code, Antigravity and OpenCode beside Codex, and the `/usage-limits` command. They follow the account and the variables set for the agent, and are dropped when the sign-in changes.
- Pull requests have a Code tab with the diff, its conversations, line comments and reviews.
- Pull requests have a Timeline tab.
- Reviewers and labels can be changed from the pull request.
- Typed comments, replies and reviews on a pull request are saved until they are sent.
- Line comments waiting for their review follow their code to newer commits when their place is certain, and say when they moved. A review that quitting cut off asks before it is sent again.
- Pull request panel: one column with one main action and a `⋯` menu. Edit the title and description, resolve review threads, comment, approve, change the draft state, revert, and add findings to the chat.
- Merging, approving, marking ready, closing, reverting and updating a branch ask for a second press. Merging and approving apply only to the commit that is shown. A branch is deleted only if it still ends at the commit that was checked.
- Text typed in the pull request panel is kept while it is sent and after a failure, and closing the window warns about it.
- The up arrow in an empty message brings back what you sent before in this chat, and the down arrow goes on to newer messages.
- System, Light and Dark appearance, with a separate theme for light and dark, and new palettes: Orchid, Grove, Ocean, Ember and Iris.
- Theme cards, a theme editor, import of T3 Code and VS Code themes, and JSON export. Custom themes and appearance modes are in the command palette too.
- A background image behind the conversation, and separate interface, prompt, code and terminal fonts with word wrap.
- Environment variables per agent, with sensitive values kept in the Keychain, literal arguments for local agents, and custom model ids.
- MCP servers over HTTP and SSE, `${NAME}` references to environment variables, and import from other agents' config files. Import shows the settings it leaves out and the project a server belongs to.
- The agent's own slash commands in the composer, a `$` skill picker, Claude's auto-compact window, and Codex sign-in with an API key.
- Diff: compare the whole branch with a base you pick, only what is not committed, the latest or any earlier turn, or one commit. Every file is stacked under a header that folds, with a file tree beside it, find in diff, and buttons for layout, line wrapping, whitespace and test files. The scope, layout, tree and test choice are remembered.
- Comment on diff or file lines and send all comments in one message.
- Files show as one surface with a tree, breadcrumbs and a tab per file.
- CSV, ZIP folders, fonts, large text and password-protected PDFs preview in place.
- File links in replies open the file at its line; a right click offers Copy file.
- Files outside the workspace open read only.
- The file tree works from the keyboard, with its row menu on `Shift+F10`, and renamed files keep their tabs and unsent comments.
- File edits save automatically; if the file changed on disk, you choose which version to keep. Kept copies can be copied or deleted under "Recovered edits".
- One "Add project" dialog: open a folder, clone a repository from a URL in the background, or start a new project from a name, with a private GitHub repository if you want one.
- Publish a local repository to GitHub, and find and link the repositories inside a project folder.
- Pin and archive projects, and give a project an emoji, a monogram or a picture as its icon.
- Start a chat without a project (`Cmd+Option+N`, `Ctrl+Alt+N` elsewhere), turn its folder into a project or initialize Git in it, and move a chat to another project.
- A chat whose folder is missing pauses until you find the folder, or choose another one.
- Choose the diff colours, whether files start folded, and whether changes open after a turn.
- "Commit & push", and Cancel for a running commit or push.
- The panel beside the chat has tabs: browser, terminal, files, changes, pull request, devices, subagents and side chat. Every chat keeps its own tabs while Tempa runs. Tabs can be dragged, closed from their menu and reopened, and the panel can fill the window. In a narrow window it opens over the chat.
- Terminal: page scroll, jump to start or latest, select all, and next or previous terminal shortcuts. Full-screen programs get Shift+PageUp and Shift+PageDown.
- Choose a terminal shell in Settings; fish no longer waits on its terminal query.
- Browser: find on page, page zoom, page appearance, search from the address bar, and viewport presets.
- Choose where chat and terminal links open with "Open links in".
- Annotate a region of your local preview and attach it to the chat.
- Keyboard shortcuts for jumping between threads, back and forward, stopping a turn, themes, appearance, reopening panels and copying pull request links.
- Snooze chats until a chosen time, and undo sidebar actions for five seconds.
- Drag chats to reorder or move them, and drop files on a chat to attach them.
- Chats settle when their pull request merges or closes, unless set to never.
- F6 moves between areas, the sidebar works from the keyboard, and the window title shows the chat's state.
- Settle chats: the check on a hovered sidebar row, or Settle thread in its menu, moves a finished chat to a Settled section. Chats without activity settle by themselves after 7 days (Settings, off / 3 / 7 / 14 days). New activity, an approval request or Bring back returns them.
- Go back and Go forward between the chats you visited, a project filter in the sidebar, a mark for each chat's agent, and how long a running turn has been going.
- Continue a turn that stopped because Tempa closed: at launch Tempa remembers the last cut-off turn of each chat with its request and agent. The chat shows a card with Continue (sends the same agent a message quoting the original request and asking it to check what is already done before finishing) and Dismiss, and `/continue` does the same. An opt-in "Continue interrupted turns" setting continues them by itself shortly after launch, at most 5 chats at once. Starting any new turn in the chat forgets the cut-off one.
- Agents start and manage Tempa chats: with "Let agents start and message chats" on in Settings (off by default), Tempa's MCP server gives agents `create_chat` (a new chat in their own project, with a worktree and branch of its own unless they ask otherwise, and a first message), `send_message`, `chat_status` and `wait_for_chat` (waits up to 10 minutes for the chat's final reply), next to `list_chats`. The server only queues each message; the open app starts it once the chat is idle, with the agent the asking agent named, the one the chat used last, or the one picked in the composer, and messages to one chat run in order. Agents reach chats of their own project only, and at most 20 messages wait at once. "Share chat history with agents" still decides whether agents can search and read chats in every project.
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
- The command palette has a new look, with groups, shortcuts at the right and a footer. Moving a chat from it asks first.
- Deleting a chat keeps a worktree that holds another repository, and asks first when commits on no branch would be lost, also with "Delete confirmation" off.
- New installs fetch from git every 30 seconds in the background; saved settings stay as they are.
- Tempa stops continuing a chat by itself after three restarts in a row.
- "Approval required" is now called "Supervised". It and the other limited modes also hold for OpenCode, which asked for nothing before.
- Edits to `.git`, `.claude`, `.codex`, editor settings and hooks always ask, also under look-alike names.
- Side chats wait until the agent confirms its read-only mode, and your deny rules hold there too.
- Sidebar rows look like T3 Code's: project and time on top, the title below with the agent's icon. The branch is hidden until you add it under "Customize", which replaces "Sidebar density".
- The undo notice sits in the sidebar's footer, where it covers nothing.
- A folded project folder no longer lists the chats that wait for you; its dot tells. The folder's menu opens with a right click or `Shift+F10`.
- Settings opens over the page you were on as one window with a page for each topic, like in T3 Code. `/` searches every setting, "Restore defaults" on General puts the preferences of every page back after asking, choices are drop-down menus, and shortcuts are grouped with their key as the button that changes them.
- The `/` and `@` lists sit on the composer like in T3 Code. Arrow keys move, Enter or Tab picks, and Escape puts the list away for that word. A pick replaces only the word at the caret, folders can be mentioned, and `/model` opens the model picker.
- Without an open chat the window asks "What should we work on?" and offers to add a project or to start without one.
- Changing a project's folder restarts its chats and repairs worktrees that were moved with it.
- Custom colour overrides now live in a "My colors" theme, and preset export and import include the light and dark themes. Older versions of Tempa cannot read the new preset files.
- The diff opens on the whole branch instead of only uncommitted changes. Edit, stage, unstage and revert moved to the "…" menu of each file, checkpoints to the "…" menu of the panel, and the commit row is hidden until you turn on "Git actions" there.
- Changes, pull requests, devices and file previews open beside the chat instead of replacing it.
- Shortcuts: `Cmd+B` shows the sidebar, `Cmd+\` the files, `Cmd+Shift+J` the browser and `Cmd+Shift+B` the thread details (`Ctrl` elsewhere). New: `Cmd+Option+B` for the panel, `Cmd+Option+E` to maximize it, `Cmd+T` for a new tab and `Cmd+D` for the changes. `Cmd+W` closes the open tab first, then the window.
- A new chat opens on one question, "What should we build in <project>?", with the composer under it in the middle of the window. The project in the question is a menu: picking another one, or adding a folder, takes the message you were writing along. The starter prompts are gone.
- New default look, ported from [T3 Code](https://github.com/pingdotgg/t3code) (MIT, see `THIRD_PARTY_NOTICES.md`): black and near-white palettes, larger text, chats as cards in one list, and a header per column in place of the window title bar. The previous look stays available as the Tempa Forge theme. The Projects / Recent / Status switch is gone; "Group chats by project" in Settings brings folders back.
- Composer, laid out like T3 Code's: one card with the text on top and attach, model and a round Send button below. The model button opens one popup with the agents down the left, a search over every agent's models, stars for favorites, the model's effort and other options on the right, and the permission mode along the bottom. It stays open while you set things up.
- Thread details card beside the chat (or over it in a narrow window; the list button in the header toggles it): where the chat runs, Open in editor for the editors installed on this computer, the run script, the branch and its menu, the next git step as one click ("Commit, push & PR", then "Commit & push" or "Push"), the changes, spotlight, and context, cost and account limits. Right-click it to choose what it shows.
- Chat timeline, laid out like T3 Code's: prompts are quiet bubbles on the right with their time and actions beside them on hover, replies are plain text, tables are rows between hairlines, and the work of a finished turn folds into one "Worked for 2m 14s" line. A running turn counts up under its prompt. The changed files of a chat show as a folder tree with an Open diff button.
- Chat layout: the user's messages sit on the right as bubbles (at most 85% wide) while agent replies keep the full column; the composer's controls fit one row (attach, agent, model and effort on the left; a Plan toggle, the permission picker and Send on the right), with the branch and context use moved to a small status line under the box; the permission card and start screen use the same shield icon and left-aligned layout.
- Split `workspace` and `settings_view` into focused submodules for maintainability.
- CI runs `cargo clippy` and `cargo test` with `--locked`.

### Fixed
- Archiving a chat after its pull request merged, or deleting it, no longer removes a worktree that holds commits on no branch, an unfinished rebase, another repository or changes in a linked repository.
- Agents can no longer use a looser chat to get around their own permission mode, or a chat outside plan mode while they plan.
- Agents can no longer write files through Tempa without asking.
- Tempa no longer sends a message to an agent that is stuck in a looser mode than the chat's.
- Permission rules now see commands that agents report late.
- Holding `Cmd+Enter` (`Ctrl+Enter` elsewhere) no longer approves or posts a second time on a pull request.
- A pull request whose creation, comment or reading failed or stayed unclear is no longer reported as done or as empty.
- Large GitHub pull requests show their diff.
- Only web and mail links open outside Tempa.
- Downloading a file onto itself no longer empties it, and a replaced file keeps its permissions.
- Saving a provider form no longer overwrites what another window saved, loses a row typed meanwhile or saves for a removed provider.
- Search results and arrow keys scroll to the right place on the Providers page.
- Rewind no longer restores files from another folder, and the diff lists only the checkpoints of its own folder.
- Publishing pushes to the new repository also when the branch follows another remote or a tag has the branch's name.
- Moving a chat and "Turn into project" no longer freeze the window, and closing the window stops running clones.
- Follow-ups that wait in a chat are sent after a folder change failed.
- Leaving Settings no longer keeps an unsaved theme on screen; the draft returns when you reopen Appearance.
- An older single-mode theme no longer undoes your Light or Dark choice at each launch.
- Error text is readable in every built-in theme.
- A failed or stale save no longer loses or mixes up settings, MCP servers or secrets, and an MCP value with several variables resolves correctly.
- Named accounts no longer inherit API keys, base URLs or cloud backends from the environment Tempa started in.
- A command from another agent's message is never run as one, and a command sent in plan mode waits until the agent confirms plan mode.
- Custom agents with non-Latin names no longer replace each other.
- A follow-up queued in a chat that was stopped earlier is sent again when its turn comes.
- Unsaved file edits are no longer lost on view changes, failed saves or quit; only "Discard edits" throws them away.
- Commit and push results stay visible, a failed or cancelled commit is never reported as committed, and what was staged is put back.
- Commits, pushes and reverts in one folder take turns, also after the window is reopened. Closing the window asks first while a git step runs or a commit message is typed.
- Review comments stay with their chat and keep the lines they quoted.
- Rewind, branch switch, pull request checkout and update from base wait for a running git step in the same folder.
- A failed commit no longer stages the reverse of a commit made meanwhile, and a stopped commit that may have landed says so.
- Deleting recovered text asks first, and half-written copies can be deleted.
- "Latest turn" shows the turn of the open chat, and settings no longer reset after a failed read.
- Merging a pull request only merges the commit that was on screen, and "Merge PR" on GitLab no longer queues the merge instead of merging.

## [0.1.0]

### Added
- Native Rust + GPUI desktop workspace for AI coding agents.
- Agent connections over ACP with permission prompts, model and mode selection.
- Isolated git worktrees per thread, checkpoints, and review/commit flow.
- Persistent local store for projects, threads, runs, and search.
- Repo-map memory and rule-file loading for agent context.
- Integrated terminal, file explorer, preview, device, and pull-request panels.
- Themes, settings, and onboarding.
