//! The action allowlist and GPUI bindings shared by startup and the shortcut editor.
use std::collections::BTreeMap;

use gpui_kit::component::input as edit;
use gpui_kit::{
    Action, App, KeyBinding, KeyBindingContextPredicate, Keystroke, Menu, MenuItem, OsAction,
    SystemMenuType, Unbind,
};

use perihelion_engine::SendShortcut;

use crate::browser_view::keys::{FindInPage, FocusAddress, ReloadPage, ResetZoom, ZoomIn, ZoomOut};
use crate::terminal_view::{NextTerminal, PreviousTerminal, SplitTerminal, SplitTerminalVertical};
use crate::workspace::*;
use crate::zoom::{ActualSize, ZoomInApp, ZoomOutApp};

pub(crate) type Overrides = BTreeMap<String, Option<String>>;

/// Where a shortcut works, as T3's `when` rules say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    Anywhere,
    OutsideTerminal,
    OutsideTerminalAndBrowser,
    Terminal,
    Browser,
    Composer,
    ModelPicker,
    OutsideModelPicker,
    Usage,
}

impl Place {
    /// How Settings says it; `None` for everywhere.
    pub(crate) fn when(self) -> Option<&'static str> {
        Some(match self {
            Self::Anywhere => return None,
            Self::OutsideTerminal => "Not in the terminal",
            Self::OutsideTerminalAndBrowser => "Not in the terminal or browser",
            Self::Terminal => "In the terminal",
            Self::Browser => "In the browser",
            Self::Composer => "In the composer",
            Self::ModelPicker => "While the model picker is open",
            Self::OutsideModelPicker => "Not while the model picker is open",
            Self::Usage => "On the usage page",
        })
    }

    /// The key contexts it is bound in.
    fn contexts(self) -> &'static [&'static str] {
        match self {
            Self::Terminal => &[TERMINAL_CONTEXT],
            Self::Browser => &[BROWSER_CONTEXT, "PerihelionBrowser > Input"],
            Self::Composer => &COMPOSER_CONTEXTS,
            Self::ModelPicker => &["PerihelionModelPicker", "PerihelionModelPicker > Input"],
            Self::Usage => &[USAGE_CONTEXT],
            _ => &[KEY_CONTEXT],
        }
    }

    /// Focused surfaces that keep the key from the rest of the window.
    fn keeps_its_keys(self) -> &'static [&'static str] {
        match self {
            Self::OutsideTerminal => &[TERMINAL_CONTEXT],
            Self::OutsideTerminalAndBrowser => &[TERMINAL_CONTEXT, BROWSER_CONTEXT],
            _ => &[],
        }
    }

    /// Whether both can be in force at once, so that one key cannot serve both.
    pub(crate) fn overlaps(self, other: Self) -> bool {
        use Place::*;
        let excludes = |a, b| {
            matches!(
                (a, b),
                (
                    Terminal,
                    OutsideTerminal
                        | OutsideTerminalAndBrowser
                        | Browser
                        | Composer
                        | ModelPicker
                        | Usage
                ) | (
                    Browser,
                    OutsideTerminalAndBrowser | Composer | ModelPicker | Usage
                ) | (ModelPicker, OutsideModelPicker | Usage)
                    | (Composer, Usage)
            )
        };
        !(excludes(self, other) || excludes(other, self))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Shortcut {
    pub id: &'static str,
    pub label: &'static str,
    pub default: &'static str,
    /// Further keys T3 gives it; they go with the default only.
    pub also: &'static [&'static str],
    pub place: Place,
    pub action: &'static dyn Action,
}

const fn on(
    place: Place,
    id: &'static str,
    label: &'static str,
    default: &'static str,
    action: &'static dyn Action,
) -> Shortcut {
    Shortcut {
        id,
        label,
        default,
        also: &[],
        place,
        action,
    }
}

const fn per_os(mac: &'static str, other: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        other
    }
}

const fn per_os_list(
    mac: &'static [&'static str],
    other: &'static [&'static str],
) -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        mac
    } else {
        other
    }
}

/// In T3's order: by its command id, the usage keys together. Perihelion's own follow.
/// Ids are the ones stored settings use, a few older than T3's.
pub(crate) const SHORTCUTS: &[Shortcut] = &[
    on(
        Place::OutsideTerminal,
        "appearance.cycle",
        "Appearance: Cycle",
        "mod-alt-shift-a",
        &CycleAppearance,
    ),
    on(
        Place::OutsideTerminal,
        "chat.citeSelection",
        "Chat: Cite Selection",
        "",
        &CiteSelection,
    ),
    on(
        Place::OutsideTerminalAndBrowser,
        "chat.find",
        "Chat: Find",
        "mod-f",
        &OpenRootThreadFind,
    ),
    on(
        Place::OutsideTerminal,
        "chat.new",
        "Chat: New",
        "mod-n",
        &NewChat,
    )
    .also(&["mod-shift-o"]),
    on(
        Place::OutsideTerminal,
        "chat.newLocal",
        "Chat: New Local",
        "mod-shift-n",
        &NewLocalChat,
    ),
    on(
        Place::OutsideTerminal,
        "chat.newWithoutProject",
        "Chat: New Without Project",
        "mod-alt-n",
        &NewScratchChat,
    ),
    on(
        Place::OutsideTerminal,
        "app.commandPalette",
        "Command Palette: Toggle",
        "mod-k",
        &OpenCommandPalette,
    ),
    on(
        Place::OutsideTerminal,
        "composer.branch",
        "Composer: Branch",
        "mod-shift-g",
        &OpenBranchMenu,
    ),
    on(
        Place::OutsideTerminalAndBrowser,
        "composer.decreaseEffort",
        "Composer: Decrease Effort",
        "ctrl-shift-,",
        &LowerEffort,
    )
    .also(&["ctrl-<"]),
    on(
        Place::OutsideTerminal,
        "composer.dictation",
        "Composer: Dictate",
        "mod-shift-d",
        &Dictate,
    ),
    on(
        Place::OutsideTerminal,
        "composer.effort",
        "Composer: Effort",
        "mod-shift-e",
        &PickEffort,
    ),
    on(
        Place::OutsideTerminalAndBrowser,
        "composer.increaseEffort",
        "Composer: Increase Effort",
        "ctrl-shift-.",
        &RaiseEffort,
    )
    .also(&["ctrl->"]),
    on(
        Place::OutsideTerminal,
        "composer.mode",
        "Composer: Mode",
        "mod-shift-a",
        &ComposerMode,
    ),
    on(
        Place::Composer,
        "composer.pasteInline",
        "Composer: Paste as Text",
        "mod-shift-v",
        &PasteInline,
    ),
    on(
        Place::OutsideTerminal,
        "composer.previousWorktree",
        "Composer: Previous Worktree",
        "mod-shift-l",
        &PreviousWorktree,
    ),
    on(
        Place::Composer,
        "composer.sendAlternate",
        "Composer: Opposite Queue or Steer Action",
        "mod-enter",
        &SendAlternate,
    ),
    on(
        Place::Composer,
        "composer.sendBackground",
        "Composer: Start in Background",
        "mod-enter",
        &SendInBackground,
    )
    .also(&["mod-alt-enter"]),
    on(
        Place::Composer,
        "composer.sendAndNewThread",
        "Composer: Send and Start New Thread",
        "mod-alt-enter",
        &SendAndNewThread,
    ),
    on(
        Place::Composer,
        "composer.sendAndNextThread",
        "Composer: Send and Go to Next Thread",
        "mod-enter",
        &SendAndNextThread,
    ),
    on(
        Place::Composer,
        "composer.stash",
        "Composer: Stash Prompt",
        "mod-s",
        &StashPrompt,
    ),
    on(
        Place::OutsideTerminal,
        "composer.workspace",
        "Composer: Workspace",
        "mod-shift-x",
        &OpenWorkspaceMenu,
    ),
    on(
        Place::OutsideTerminal,
        "diff.toggle",
        "Diff: Toggle",
        "mod-d",
        &ToggleDiff,
    ),
    on(
        Place::Anywhere,
        "editor.openFavorite",
        "Editor: Open Favorite",
        "mod-o",
        &OpenFavoriteEditor,
    ),
    on(
        Place::OutsideTerminal,
        "filePicker.toggle",
        "File Picker: Toggle",
        "mod-p",
        &OpenFilePicker,
    ),
    on(
        Place::ModelPicker,
        "modelPicker.jump.1",
        "Model Picker: Jump: 1",
        "mod-1",
        &PickModel1,
    ),
    on(
        Place::ModelPicker,
        "modelPicker.jump.2",
        "Model Picker: Jump: 2",
        "mod-2",
        &PickModel2,
    ),
    on(
        Place::ModelPicker,
        "modelPicker.jump.3",
        "Model Picker: Jump: 3",
        "mod-3",
        &PickModel3,
    ),
    on(
        Place::ModelPicker,
        "modelPicker.jump.4",
        "Model Picker: Jump: 4",
        "mod-4",
        &PickModel4,
    ),
    on(
        Place::ModelPicker,
        "modelPicker.jump.5",
        "Model Picker: Jump: 5",
        "mod-5",
        &PickModel5,
    ),
    on(
        Place::ModelPicker,
        "modelPicker.jump.6",
        "Model Picker: Jump: 6",
        "mod-6",
        &PickModel6,
    ),
    on(
        Place::ModelPicker,
        "modelPicker.jump.7",
        "Model Picker: Jump: 7",
        "mod-7",
        &PickModel7,
    ),
    on(
        Place::ModelPicker,
        "modelPicker.jump.8",
        "Model Picker: Jump: 8",
        "mod-8",
        &PickModel8,
    ),
    on(
        Place::ModelPicker,
        "modelPicker.jump.9",
        "Model Picker: Jump: 9",
        "mod-9",
        &PickModel9,
    ),
    on(
        Place::ModelPicker,
        "modelPicker.nextProvider",
        "Model Picker: Next Provider",
        "mod-shift-down",
        &NextModelProvider,
    ),
    on(
        Place::ModelPicker,
        "modelPicker.previousProvider",
        "Model Picker: Previous Provider",
        "mod-shift-up",
        &PreviousModelProvider,
    ),
    on(
        Place::OutsideTerminal,
        "modelPicker.toggle",
        "Model Picker: Toggle",
        "mod-shift-m",
        &ToggleModelPicker,
    ),
    on(
        Place::OutsideTerminal,
        "navigation.back",
        "Navigation: Back",
        "mod-[",
        &NavigateBack,
    ),
    on(
        Place::OutsideTerminal,
        "navigation.forward",
        "Navigation: Forward",
        "mod-]",
        &NavigateForward,
    ),
    on(
        Place::Browser,
        "preview.find",
        "Preview: Find on Page",
        "mod-f",
        &FindInPage,
    ),
    on(
        Place::Browser,
        "preview.focusUrl",
        "Preview: Focus URL",
        "mod-l",
        &FocusAddress,
    ),
    on(
        Place::Browser,
        "preview.refresh",
        "Preview: Refresh",
        "mod-r",
        &ReloadPage,
    ),
    on(
        Place::Browser,
        "preview.resetZoom",
        "Preview: Reset Zoom",
        "mod-0",
        &ResetZoom,
    ),
    on(
        Place::Anywhere,
        "view.browser",
        "Preview: Toggle",
        "mod-shift-j",
        &ToggleBrowser,
    ),
    on(
        Place::Browser,
        "preview.zoomIn",
        "Preview: Zoom In",
        "mod-=",
        &ZoomIn,
    )
    .also(&["mod-+"]),
    on(
        Place::Browser,
        "preview.zoomOut",
        "Preview: Zoom Out",
        "mod--",
        &ZoomOut,
    ),
    on(
        Place::OutsideTerminal,
        "projectSearch.toggle",
        "Project Search: Toggle",
        "mod-shift-f",
        &OpenProjectSearch,
    ),
    on(
        Place::OutsideTerminal,
        "pullRequest.copyNumber",
        "Pull Request: Copy Number",
        "mod-shift-k",
        &CopyPullRequestNumber,
    ),
    on(
        Place::OutsideTerminal,
        "rightPanel.close",
        "Right Panel: Close",
        "mod-w",
        &CloseTab,
    ),
    on(
        Place::OutsideTerminal,
        "rightPanel.new",
        "Right Panel: New",
        "mod-t",
        &NewPanelTab,
    ),
    on(
        Place::Anywhere,
        "rightPanel.toggle",
        "Right Panel: Toggle",
        "mod-alt-b",
        &ToggleRightPanel,
    ),
    on(
        Place::Anywhere,
        "rightPanel.toggleMaximized",
        "Right Panel: Toggle Maximized",
        "mod-alt-e",
        &TogglePanelSize,
    ),
    on(
        Place::Anywhere,
        "view.sidebar",
        "Sidebar: Toggle",
        "mod-b",
        &ToggleSidebar,
    ),
    on(
        Place::Terminal,
        "terminal.close",
        "Terminal: Close",
        "mod-w",
        &CloseTerminalTab,
    ),
    on(
        Place::Terminal,
        "terminal.new",
        "Terminal: New",
        "mod-n",
        &NewTerminalTab,
    ),
    on(
        Place::Terminal,
        "terminal.next",
        "Terminal: Next",
        per_os("mod-}", "ctrl-alt-]"),
        &NextTerminal,
    ),
    on(
        Place::Terminal,
        "terminal.previous",
        "Terminal: Previous",
        per_os("mod-{", "ctrl-alt-["),
        &PreviousTerminal,
    ),
    on(
        Place::Terminal,
        "terminal.split",
        "Terminal: Split",
        "mod-d",
        &SplitTerminal,
    ),
    on(
        Place::Terminal,
        "terminal.splitVertical",
        "Terminal: Split Vertical",
        "mod-shift-d",
        &SplitTerminalVertical,
    ),
    on(
        Place::Anywhere,
        "view.terminal",
        "Terminal: Toggle",
        "mod-j",
        &ToggleTerminal,
    ),
    on(
        Place::OutsideTerminal,
        "theme.select",
        "Theme: Select",
        "mod-alt-a",
        &ChangeTheme,
    ),
    on(
        Place::OutsideTerminal,
        "thread.copyReference",
        "Copy Link: Right Panel or Thread",
        "mod-shift-c",
        &CopyPullRequest,
    ),
    on(
        Place::Composer,
        "thread.editQueuedMessage",
        "Queue: Edit Last Queued Message",
        "alt-up",
        &EditLastQueued,
    ),
    on(
        Place::OutsideModelPicker,
        "thread.jump.1",
        "Thread: Jump: 1",
        "mod-1",
        &JumpThread1,
    ),
    on(
        Place::OutsideModelPicker,
        "thread.jump.2",
        "Thread: Jump: 2",
        "mod-2",
        &JumpThread2,
    ),
    on(
        Place::OutsideModelPicker,
        "thread.jump.3",
        "Thread: Jump: 3",
        "mod-3",
        &JumpThread3,
    ),
    on(
        Place::OutsideModelPicker,
        "thread.jump.4",
        "Thread: Jump: 4",
        "mod-4",
        &JumpThread4,
    ),
    on(
        Place::OutsideModelPicker,
        "thread.jump.5",
        "Thread: Jump: 5",
        "mod-5",
        &JumpThread5,
    ),
    on(
        Place::OutsideModelPicker,
        "thread.jump.6",
        "Thread: Jump: 6",
        "mod-6",
        &JumpThread6,
    ),
    on(
        Place::OutsideModelPicker,
        "thread.jump.7",
        "Thread: Jump: 7",
        "mod-7",
        &JumpThread7,
    ),
    on(
        Place::OutsideModelPicker,
        "thread.jump.8",
        "Thread: Jump: 8",
        "mod-8",
        &JumpThread8,
    ),
    on(
        Place::OutsideModelPicker,
        "thread.jump.9",
        "Thread: Jump: 9",
        "mod-9",
        &JumpThread9,
    ),
    on(
        Place::Anywhere,
        "thread.next",
        "Thread: Next",
        "ctrl-tab",
        &NextThread,
    )
    .also(&["mod-}", "mod-shift-]"]),
    on(
        Place::Anywhere,
        "thread.nextTurn",
        "Thread: Next Turn",
        "",
        &NextTurn,
    ),
    on(
        Place::OutsideTerminal,
        "thread.pin",
        "Thread: Pin",
        "mod-shift-p",
        &PinThread,
    ),
    on(
        Place::OutsideTerminal,
        "thread.popout",
        "Thread: Pop Out Into Window",
        "",
        &PopOutThread,
    ),
    on(
        Place::Anywhere,
        "thread.previous",
        "Thread: Previous",
        "ctrl-shift-tab",
        &PreviousThread,
    )
    .also(&["mod-{", "mod-shift-["]),
    on(
        Place::Anywhere,
        "thread.previousTurn",
        "Thread: Previous Turn",
        "",
        &PreviousTurn,
    ),
    on(
        Place::Anywhere,
        "thread.recent.next",
        "Recent Threads: Next",
        "",
        &RecentThreadNext,
    ),
    on(
        Place::Anywhere,
        "thread.recent.previous",
        "Recent Threads: Previous",
        "",
        &RecentThreadPrevious,
    ),
    on(
        Place::Anywhere,
        "thread.regenerateTitle",
        "Thread: Regenerate Title",
        "",
        &RegenerateTitle,
    ),
    on(
        Place::OutsideTerminal,
        "thread.settle",
        "Thread: Settle",
        "mod-shift-s",
        &SettleThread,
    ),
    on(
        Place::OutsideTerminal,
        "thread.steerQueuedMessage",
        "Queue: Send First Queued Message",
        "mod-shift-enter",
        &SendFirstQueued,
    )
    .also(per_os_list(&["ctrl-enter"], &[])),
    on(
        Place::OutsideTerminalAndBrowser,
        "thread.stop",
        "Thread: Stop",
        "escape",
        &StopTurn,
    ),
    on(
        Place::OutsideTerminal,
        "thread.toggleRead",
        "Thread: Toggle Read/Unread",
        "",
        &ToggleRead,
    ),
    on(
        Place::OutsideTerminal,
        "thread.undo",
        "Thread: Undo",
        "mod-z",
        &UndoThreadAction,
    ),
    on(
        Place::OutsideTerminal,
        "threadPanel.toggle",
        "Thread Panel: Toggle",
        "mod-shift-b",
        &ToggleDetails,
    ),
    on(
        Place::OutsideTerminal,
        "usage.open",
        "Usage: Toggle",
        "mod-u",
        &OpenUsage,
    ),
    on(Place::Usage, "usage.cost", "Usage: Cost", "c", &ShowCost),
    on(
        Place::Usage,
        "usage.tokens",
        "Usage: Tokens",
        "t",
        &ShowTokens,
    ),
    on(
        Place::Usage,
        "usage.limits",
        "Usage: Limits",
        "l",
        &ShowLimits,
    ),
    on(
        Place::Usage,
        "usage.period.day",
        "Usage: Past 24h",
        "mod-shift-1",
        &PastDay,
    )
    .also(&["mod-!"]),
    on(
        Place::Usage,
        "usage.period.week",
        "Usage: 7 Days",
        "mod-shift-2",
        &PastWeek,
    )
    .also(&["mod-@"]),
    on(
        Place::Usage,
        "usage.period.month",
        "Usage: 30 Days",
        per_os("mod-alt-3", "mod-shift-3"),
        &PastMonth,
    )
    .also(per_os_list(&[], &["mod-#"])),
    on(
        Place::Usage,
        "usage.period.quarter",
        "Usage: 90 Days",
        per_os("mod-alt-4", "mod-shift-4"),
        &PastQuarter,
    )
    .also(per_os_list(&[], &["mod-$"])),
    on(
        Place::Anywhere,
        "rightPanel.reopen",
        "Reopen Closed Tab",
        "mod-shift-t",
        &ReopenClosedPanel,
    ),
    on(
        Place::Anywhere,
        "workspace.focusNext",
        "Focus Next Workspace Area",
        "f6",
        &FocusNextArea,
    )
    .also(&["mod-f6"]),
    on(
        Place::Anywhere,
        "workspace.focusPrevious",
        "Focus Previous Workspace Area",
        "shift-f6",
        &FocusPreviousArea,
    )
    .also(&["mod-shift-f6"]),
    on(
        Place::Anywhere,
        "app.settings",
        "Settings",
        "mod-,",
        &OpenSettings,
    ),
    on(
        Place::Anywhere,
        "view.files",
        "Toggle File Explorer",
        "mod-\\",
        &ToggleFileExplorer,
    ),
    on(
        Place::Anywhere,
        "view.sideChat",
        "Toggle Side Chat",
        "mod-;",
        &ToggleSideChat,
    ),
    on(
        Place::Anywhere,
        "themeEditor.toggle",
        "Theme Editor: Toggle",
        "mod-alt-shift-t",
        &ToggleThemeEditor,
    ),
    on(
        Place::Anywhere,
        "view.appearance",
        "Toggle Appearance",
        "",
        &ToggleAppearance,
    ),
];

pub(crate) const fn primary_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    }
}

const fn primary_modifier() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    }
}

pub(crate) const fn quit_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-q"
    } else {
        "ctrl-q"
    }
}

/// Some defaults, such as Escape and Ctrl+Tab, have no main modifier.
fn native_chord(chord: &str) -> String {
    match chord.strip_prefix("mod-") {
        Some(key) => format!("{}-{key}", primary_modifier()),
        None => chord.to_owned(),
    }
}

/// The chord as keys of this platform, for a key cap.
pub(crate) fn keystroke(chord: &str, cx: &App) -> Option<Keystroke> {
    Keystroke::parse_with_os(&native_chord(chord), cx.platform_info().os).ok()
}

pub(crate) fn display_chord(chord: &str) -> String {
    let alt = if cfg!(target_os = "macos") {
        "Option"
    } else {
        "Alt"
    };
    let modifiers = [
        ("mod-", primary_label()),
        ("ctrl-", "Ctrl"),
        ("alt-", alt),
        ("shift-", "Shift"),
    ];
    let (mut shown, mut key) = (String::new(), chord);
    while let Some((name, rest)) = modifiers
        .iter()
        .find_map(|(prefix, name)| Some((*name, key.strip_prefix(prefix)?)))
    {
        shown = shown + name + "+";
        key = rest;
    }
    match key {
        "escape" => shown + "Esc",
        "tab" => shown + "Tab",
        "enter" => shown + "Enter",
        "up" => shown + "Up",
        "down" => shown + "Down",
        // macOS reports a shifted bracket as a brace.
        "{" => shown + "Shift+[",
        "}" => shown + "Shift+]",
        key => shown + &key.to_ascii_uppercase(),
    }
}

impl Shortcut {
    const fn also(mut self, keys: &'static [&'static str]) -> Self {
        self.also = keys;
        self
    }

    /// The key it has unless the user changes it; some start without one.
    pub(crate) fn default_chord(self) -> Option<&'static str> {
        Some(self.default).filter(|chord| !chord.is_empty())
    }

    /// Ctrl+Tab, with or without Shift, for the recent-thread switcher: it
    /// stays open while Ctrl is held.
    fn takes(self, chord: &str) -> bool {
        (self.id.starts_with("thread.recent.") && matches!(chord, "ctrl-tab" | "ctrl-shift-tab"))
            || (self.sends() && matches!(chord, "mod-enter" | "mod-shift-enter" | "mod-alt-enter"))
    }

    /// One of the composer's send keys. Each acts in chat states of its own, so
    /// they may share a key, as in T3.
    fn sends(self) -> bool {
        self.id.starts_with("composer.send")
    }

    pub(crate) fn matches(self, query: &str, current: Option<&str>) -> bool {
        query.split_whitespace().all(|term| {
            self.label.to_ascii_lowercase().contains(term)
                || self.id.to_ascii_lowercase().contains(term)
                || display_chord(self.default)
                    .to_ascii_lowercase()
                    .contains(term)
                || current.is_some_and(|key| display_chord(key).to_ascii_lowercase().contains(term))
                || (current.is_none() && "unassigned".contains(term))
        })
    }
}

fn valid_shape(chord: &str) -> bool {
    let Some(rest) = chord.strip_prefix("mod-") else {
        return false;
    };
    let key = rest.strip_prefix("shift-").unwrap_or(rest);
    (key.len() == 1
        && (key.as_bytes()[0].is_ascii_lowercase()
            || key.as_bytes()[0].is_ascii_digit()
            || key.as_bytes()[0].is_ascii_punctuation()))
        || key.strip_prefix('f').is_some_and(|n| {
            n.parse::<u8>()
                .ok()
                .is_some_and(|n| (1..=24).contains(&n) && format!("f{n}") == key)
        })
}

pub(crate) fn capture(item: Shortcut, keystroke: &Keystroke) -> Result<String, &'static str> {
    let mods = keystroke.modifiers;
    if mods.control && !mods.platform && !mods.alt && keystroke.key == "tab" {
        let chord = if mods.shift {
            "ctrl-shift-tab"
        } else {
            "ctrl-tab"
        };
        if item.takes(chord) {
            return Ok(chord.into());
        }
    }
    let allowed_modifier = if cfg!(target_os = "macos") {
        mods.platform && !mods.control
    } else {
        mods.control && !mods.platform
    };
    if allowed_modifier && keystroke.key == "enter" && !mods.function {
        let chord = match (mods.shift, mods.alt) {
            (false, false) => "mod-enter",
            (true, false) => "mod-shift-enter",
            (false, true) => "mod-alt-enter",
            _ => "",
        };
        if item.takes(chord) {
            return Ok(chord.into());
        }
    }
    if !allowed_modifier || mods.alt || mods.function {
        return Err("Use the main modifier shown above, optionally with Shift.");
    }
    let key = keystroke.key.to_ascii_lowercase();
    let chord = format!("mod-{}{key}", if mods.shift { "shift-" } else { "" });
    if !valid_shape(&chord) {
        return Err("Choose a letter, number, punctuation key, or function key.");
    }
    Ok(chord)
}

// App/system and native text editing keys can exist outside GPUI's keymap.
const RESERVED: &[&str] = &[
    "mod-a",
    "mod-c",
    "mod-v",
    "mod-x",
    "mod-z",
    "mod-shift-z",
    "mod-y",
    "mod-f",
    "mod-q",
    "mod-w",
    "mod-m",
    "mod-h",
    "mod-shift-c",
    "mod-shift-v",
    "mod-`",
];
// GPUI reports shifted symbols on macOS without retaining `Shift` (e.g. `#`).
const MAC_RESERVED: &[&str] = &[
    "mod-shift-3",
    "mod-shift-4",
    "mod-shift-5",
    "mod-shift-6",
    "mod-shift-`",
    "mod-#",
    "mod-$",
    "mod-%",
    "mod-^",
    "mod-~",
];

const TERMINAL_CONTEXT: &str = "PerihelionTerminal";
const BROWSER_CONTEXT: &str = "PerihelionBrowser";
/// The message box, and not the model picker's search inside the composer.
const COMPOSER_CONTEXTS: [&str; 1] = ["PerihelionComposer > Input && !PerihelionModelPicker"];
/// Where Find wins over a text field's own.
const CHAT_CONTEXTS: [&str; 3] = [
    "PerihelionChat",
    "PerihelionChat > Input",
    "PerihelionChat > Textarea",
];
/// Toggles the sidebar; a shell steps back a letter with it.
const SHELL_KEYS: [&str; 1] = ["mod-b"];

fn owned(binding: &KeyBinding) -> bool {
    let ours = |name: &str| {
        name == OpenThreadFind.name() || SHORTCUTS.iter().any(|item| item.action.name() == name)
    };
    match binding.action().as_any().downcast_ref::<Unbind>() {
        Some(unbind) => ours(unbind.0.as_ref()),
        None => ours(binding.action().name()),
    }
}

fn load(chord: &str, action: Box<dyn Action>, context: &str, cx: &App) -> Option<KeyBinding> {
    KeyBinding::load(
        &native_chord(chord),
        action,
        Some(KeyBindingContextPredicate::parse(context).ok()?.into()),
        false,
        None,
        cx,
    )
    .ok()
}

/// Leaves `chord` to what has the focus in `context`.
fn guard(item: Shortcut, chord: &str, context: &str, cx: &App) -> Option<KeyBinding> {
    load(
        chord,
        Box::new(Unbind(item.action.name().into())),
        context,
        cx,
    )
}

fn reserved_reason(chord: &str, cx: &App) -> Option<String> {
    if !valid_shape(chord) {
        return Some("That key combination is not supported.".into());
    }
    if RESERVED.contains(&chord) || (cfg!(target_os = "macos") && MAC_RESERVED.contains(&chord)) {
        return Some(
            "That combination is reserved for editing, the terminal, or the system.".into(),
        );
    }
    let key = keystroke(chord, cx)?;
    let bindings = cx.key_bindings();
    let keymap = bindings.borrow();
    // Every configurable action shares the Perihelion workspace. A known local editor,
    // menu, or input binding can be a descendant of it. Refuse overlaps rather than
    // relying on dispatch precedence or replacing the existing local behavior.
    keymap
        .bindings()
        .find(|binding| {
            !owned(binding)
                // The window's zoom sits at the root: a key the user chose wins over it.
                && !binding.action().name().starts_with("perihelion_zoom::")
                && binding
                    .match_keystrokes(std::slice::from_ref(&key))
                    .is_some()
        })
        .map(|binding| {
            let scope = binding.predicate().map_or_else(
                || "the app".to_owned(),
                |context| match context.to_string().as_str() {
                    "Input" | "Textarea" => "text inputs".to_owned(),
                    TERMINAL_CONTEXT => "the terminal".to_owned(),
                    _ => "another input context".to_owned(),
                },
            );
            format!("That combination is already used in {scope}.")
        })
}

/// Resolves a persisted map defensively, without letting an invalid hand edit or a
/// new upstream default create two actions on the same shortcut. Customizations that
/// conflict with each other go back to their own defaults. A default gives way to a
/// customization, so a shortcut added by an update never takes a chosen key.
pub(crate) fn effective<'a>(
    overrides: &'a Overrides,
    cx: &App,
) -> BTreeMap<&'static str, Option<&'a str>> {
    let mut keys: BTreeMap<_, _> = SHORTCUTS
        .iter()
        .map(|item| {
            let chord = match overrides.get(item.id) {
                Some(None) => None,
                Some(Some(chord))
                    if chord == item.default
                        || item.takes(chord)
                        || reserved_reason(chord, cx).is_none() =>
                {
                    Some(chord.as_str())
                }
                _ => item.default_chord(),
            };
            (item.id, chord)
        })
        .collect();
    // The actions whose key a customization of another action also uses.
    let taken = |keys: &BTreeMap<_, Option<&str>>, custom: bool| -> Vec<&Shortcut> {
        let customized = |item: &&Shortcut| keys[item.id].is_some_and(|key| key != item.default);
        SHORTCUTS
            .iter()
            .filter(|item| customized(item) == custom && keys[item.id].is_some())
            .filter(|item| {
                SHORTCUTS.iter().filter(customized).any(|other| {
                    other.id != item.id
                        && !(other.sends() && item.sends())
                        && other.place.overlaps(item.place)
                        && keys[other.id] == keys[item.id]
                })
            })
            .collect()
    };
    for item in taken(&keys, true) {
        keys.insert(item.id, item.default_chord());
    }
    for item in taken(&keys, false) {
        keys.insert(item.id, None);
    }
    keys
}

pub(crate) fn validate(
    item: Shortcut,
    chord: &str,
    overrides: &Overrides,
    cx: &App,
) -> Result<(), String> {
    if chord != item.default
        && !item.takes(chord)
        && let Some(reason) = reserved_reason(chord, cx)
    {
        return Err(reason);
    }
    let keys = effective(overrides, cx);
    if let Some(other) = SHORTCUTS.iter().find(|other| {
        other.id != item.id
            && !(other.sends() && item.sends())
            && other.place.overlaps(item.place)
            && keys[other.id] == Some(chord)
    }) {
        return Err(format!(
            "{} is assigned to {} in the workspace. Unassign or change it there first.",
            display_chord(chord),
            other.label
        ));
    }
    Ok(())
}

/// Replaces only our actions and the guards we add for them. Preserve component
/// and user-intact terminal/editing bindings, their precedence order and metadata.
#[cfg(test)]
pub(crate) fn install(overrides: &Overrides, cx: &mut App) {
    install_for(overrides, SendShortcut::Enter, cx);
}

/// The key `item` answers to under the send shortcut: where sending needs the
/// modifier itself, T3 adds Shift to the send keys' Mod+Enter.
pub(crate) fn as_sent(item: Shortcut, chord: &str, send: SendShortcut) -> &str {
    let shifts =
        send == SendShortcut::CmdEnter && item.sends() && item.id != "composer.sendAndNewThread";
    if shifts && chord == "mod-enter" {
        "mod-shift-enter"
    } else {
        chord
    }
}

/// [`install`] with the send shortcut the user chose.
pub(crate) fn install_for(overrides: &Overrides, send: SendShortcut, cx: &mut App) {
    let keys = effective(overrides, cx);
    let keymap = cx.key_bindings();
    let mut bindings: Vec<_> = keymap
        .borrow()
        .bindings()
        .filter(|binding| !owned(binding))
        .cloned()
        .collect();
    // Among bindings equally deep the later one wins, so the extra keys go first.
    for item in SHORTCUTS {
        if keys[item.id] == item.default_chord() {
            for chord in item.also {
                bind(*item, chord, false, &mut bindings, cx);
            }
        }
    }
    // The send keys go last: they win over "send first queued" and pass the key
    // on when they do not apply.
    let others = SHORTCUTS.iter().filter(|item| !item.sends());
    for item in others.chain(SHORTCUTS.iter().filter(|item| item.sends())) {
        if let Some(chord) = keys[item.id] {
            let custom = chord != item.default;
            bind(
                *item,
                as_sent(*item, chord, send),
                custom,
                &mut bindings,
                cx,
            );
        }
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    refresh_menus(cx);
}

fn bind(item: Shortcut, chord: &str, custom: bool, bindings: &mut Vec<KeyBinding>, cx: &App) {
    let mut add = |action: Box<dyn Action>, context: &str| {
        bindings.extend(load(chord, action, context, cx));
    };
    for context in item.place.contexts() {
        add(item.action.boxed_clone(), context);
    }
    match item.id {
        "chat.find" => {
            for context in CHAT_CONTEXTS {
                add(Box::new(OpenThreadFind), context);
            }
        }
        // The PDF viewer finds with the browser's key, as in T3 Code.
        "preview.find" => {
            for context in ["PerihelionPdf", "PerihelionPdf > Input"] {
                add(item.action.boxed_clone(), context);
            }
        }
        // The composer's own Enter keys would otherwise win.
        "thread.steerQueuedMessage" => {
            for context in COMPOSER_CONTEXTS {
                add(item.action.boxed_clone(), context);
            }
        }
        _ => {}
    }
    // What T3 leaves to every text field but the message box.
    if matches!(
        item.id,
        "composer.decreaseEffort" | "composer.increaseEffort"
    ) || (item.id == "thread.steerQueuedMessage" && item.also.contains(&chord))
    {
        bindings.extend(guard(item, chord, "Input", cx));
        // Equally deep, so the later one wins.
        for context in COMPOSER_CONTEXTS {
            bindings.extend(load(chord, item.action.boxed_clone(), context, cx));
        }
    }
    for context in item.place.keeps_its_keys() {
        bindings.extend(guard(item, chord, context, cx));
    }
    // On Ctrl platforms a remap could consume readline, shell or editor keys
    // that a terminal handles as raw input. Only mask our changed action there,
    // and the defaults a shell can't do without.
    if item.place == Place::Anywhere
        && cfg!(not(target_os = "macos"))
        && (custom || SHELL_KEYS.contains(&chord))
    {
        bindings.extend(guard(item, chord, TERMINAL_CONTEXT, cx));
    }
}

/// The Edit menu's rows, with T3 Code's Speech submenu where macOS has one.
fn edit_menu(items: [MenuItem; 8]) -> Vec<MenuItem> {
    let mut items = Vec::from(items);
    if cfg!(target_os = "macos") {
        items.push(MenuItem::separator());
        items.push(MenuItem::submenu(Menu::new("Speech").items([
            MenuItem::action("Start Speaking", StartSpeaking),
            MenuItem::action("Stop Speaking", StopSpeaking),
        ])));
    }
    items
}

fn refresh_menus(cx: &App) {
    cx.set_menus(vec![
        Menu::new("Perihelion").items([
            MenuItem::action("About Perihelion", About),
            MenuItem::action("Check for Updates…", CheckForUpdates),
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Perihelion", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Perihelion", QuitApp),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Chat", NewChat),
            MenuItem::separator(),
            MenuItem::action("Close Tab", CloseTab),
            MenuItem::action("Close Window", CloseWindow),
        ]),
        Menu::new("Edit").items(edit_menu([
            MenuItem::os_action("Undo", edit::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", edit::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", edit::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", edit::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", edit::Paste, OsAction::Paste),
            MenuItem::action("Paste as Text", PasteInline),
            MenuItem::os_action("Select All", edit::SelectAll, OsAction::SelectAll),
        ])),
        Menu::new("View").items([
            MenuItem::action("Toggle Sidebar", ToggleSidebar),
            MenuItem::action("Toggle File Explorer", ToggleFileExplorer),
            MenuItem::action("Toggle Terminal", ToggleTerminal),
            MenuItem::action("Toggle Browser", ToggleBrowser),
            MenuItem::action("Toggle Diff", ToggleDiff),
            MenuItem::action("Toggle Right Panel", ToggleRightPanel),
            MenuItem::action("Command Palette", OpenCommandPalette),
            MenuItem::action("Toggle Appearance", ToggleAppearance),
            MenuItem::action("Change Theme…", ChangeTheme),
            MenuItem::separator(),
            MenuItem::action("Back", NavigateBack),
            MenuItem::action("Forward", NavigateForward),
            MenuItem::separator(),
            MenuItem::action("Actual Size", ActualSize),
            MenuItem::action("Zoom In", ZoomInApp),
            MenuItem::action("Zoom Out", ZoomOutApp),
            MenuItem::separator(),
            MenuItem::action("Toggle Full Screen", ToggleFullScreen),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", MinimizeWindow),
            MenuItem::action("Zoom", ZoomWindow),
            MenuItem::separator(),
            MenuItem::action("Bring All to Front", BringAllToFront),
        ]),
        Menu::new("Help").items([
            MenuItem::action("Welcome Page", OpenWelcome),
            MenuItem::action("Check for Updates…", CheckForUpdates),
        ]),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{KeyContext, Keymap, TestAppContext};

    #[test]
    fn chords_read_like_the_keys_you_press() {
        let main = primary_label();
        assert_eq!(display_chord("mod-1"), format!("{main}+1"));
        assert_eq!(display_chord("mod-shift-k"), format!("{main}+Shift+K"));
        assert_eq!(display_chord("ctrl-shift-tab"), "Ctrl+Shift+Tab");
        assert_eq!(display_chord("escape"), "Esc");
        assert_eq!(display_chord("mod-["), format!("{main}+["));
    }

    /// Runs on macOS and on Linux, each with its own defaults and main modifier.
    #[test]
    fn default_shortcuts_never_collide() {
        let keys = |item: &Shortcut| -> Vec<String> {
            let chords = item.default_chord().into_iter().chain(item.also.to_vec());
            chords.map(native_chord).collect()
        };
        for (ix, item) in SHORTCUTS.iter().enumerate() {
            for other in &SHORTCUTS[ix + 1..] {
                // As in T3, an extra key is the terminal's own while that has the focus.
                if [item, other]
                    .iter()
                    .any(|item| item.place == Place::Terminal)
                    && item.default_chord() != other.default_chord()
                {
                    continue;
                }
                // Each send key acts in chat states of its own.
                if item.sends() && other.sends() {
                    continue;
                }
                let shared = keys(item).into_iter().find(|key| keys(other).contains(key));
                assert!(
                    !item.place.overlaps(other.place) || shared.is_none(),
                    "{} and {} both take {shared:?}",
                    item.id,
                    other.id
                );
            }
        }
    }

    fn find(id: &str) -> Shortcut {
        *SHORTCUTS.iter().find(|item| item.id == id).unwrap()
    }

    /// The action `key` runs with the focus on the innermost of `contexts`.
    fn resolved(key: &str, contexts: &[&str], cx: &App) -> Option<&'static str> {
        let contexts: Vec<_> = contexts
            .iter()
            .map(|context| KeyContext::parse(context).unwrap())
            .collect();
        let key = keystroke(key, cx)?;
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        let (bindings, _) = keymap.bindings_for_input(std::slice::from_ref(&key), &contexts);
        let name = bindings.first()?.action().name();
        SHORTCUTS
            .iter()
            .find(|item| item.action.name() == name)
            .map(|item| item.id)
    }

    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn a_key_the_user_chose_wins_over_the_zooms(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let engine = perihelion_engine::Engine::in_memory(dir.path()).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            crate::zoom::install(&engine, app);
            let overrides: Overrides = [
                ("chat.new", "mod-0"),
                ("diff.toggle", "mod-="),
                ("chat.find", "mod--"),
            ]
            .map(|(id, chord)| (id.to_owned(), Some(chord.to_owned())))
            .into();
            let keys = effective(&overrides, app);
            install(&overrides, app);
            for (id, chord) in &overrides {
                assert_eq!(keys[id.as_str()], chord.as_deref(), "{id}");
                let chord = chord.as_deref().unwrap();
                let contexts = ["Root", KEY_CONTEXT];
                assert_eq!(resolved(chord, &contexts, app), Some(id.as_str()), "{id}");
            }
        });
    }

    #[gpui_kit::test]
    fn one_key_does_what_the_focus_says(cx: &mut TestAppContext) {
        cx.update(|app| {
            gpui_kit::init(app);
            install(&Overrides::default(), app);
            let window: &[&str] = &[KEY_CONTEXT];
            let terminal: &[&str] = &[KEY_CONTEXT, TERMINAL_CONTEXT];
            let browser: &[&str] = &[KEY_CONTEXT, BROWSER_CONTEXT];
            let picker: &[&str] = &[
                KEY_CONTEXT,
                "PerihelionComposer",
                "PerihelionModelPicker",
                "Input",
            ];
            let message: &[&str] = &[KEY_CONTEXT, "PerihelionComposer", "Input"];
            let field: &[&str] = &[KEY_CONTEXT, "Input"];
            for (key, contexts, id) in [
                ("mod-n", window, "chat.new"),
                ("mod-n", terminal, "terminal.new"),
                ("mod-w", window, "rightPanel.close"),
                ("mod-w", terminal, "terminal.close"),
                ("mod-d", window, "diff.toggle"),
                ("mod-f", window, "chat.find"),
                ("mod-f", browser, "preview.find"),
                ("mod-1", window, "thread.jump.1"),
                ("mod-1", picker, "modelPicker.jump.1"),
                ("mod-shift-o", window, "chat.new"),
                ("alt-up", message, "thread.editQueuedMessage"),
                ("mod-shift-enter", field, "thread.steerQueuedMessage"),
                ("ctrl-shift-,", window, "composer.decreaseEffort"),
                ("ctrl-shift-,", message, "composer.decreaseEffort"),
            ] {
                assert_eq!(resolved(key, contexts, app), Some(id), "{key} {contexts:?}");
            }
            assert_eq!(resolved("mod-d", terminal, app), Some("terminal.split"));
            assert_eq!(
                resolved("mod-shift-d", terminal, app),
                Some("terminal.splitVertical")
            );
            assert_eq!(resolved("mod-k", terminal, app), None);
            // Another text field keeps what is meant for the message box.
            for key in [
                "alt-up",
                "ctrl-enter",
                "mod-enter",
                "ctrl-shift-,",
                "ctrl->",
            ] {
                for contexts in [picker, field] {
                    assert_eq!(resolved(key, contexts, app), None, "{key} {contexts:?}");
                }
            }
            #[cfg(target_os = "macos")]
            for contexts in [window, message] {
                assert_eq!(
                    resolved("ctrl-enter", contexts, app),
                    Some("thread.steerQueuedMessage")
                );
            }
        });
    }

    #[gpui_kit::test]
    fn a_key_conflicts_only_where_both_can_act(cx: &mut TestAppContext) {
        cx.update(|app| {
            gpui_kit::init(app);
            install(&Overrides::default(), app);
            let none = Overrides::new();
            // Terminal and window keys never meet.
            assert_eq!(
                validate(find("terminal.new"), "mod-shift-r", &none, app),
                Ok(())
            );
            let taken = Overrides::from([("chat.new".into(), Some("mod-shift-r".into()))]);
            assert_eq!(
                validate(find("terminal.new"), "mod-shift-r", &taken, app),
                Ok(())
            );
            assert!(validate(find("diff.toggle"), "mod-shift-r", &taken, app).is_err());
            // The sidebar key works in the terminal too.
            assert!(validate(find("terminal.new"), "mod-b", &none, app).is_err());
        });
    }

    #[gpui_kit::test]
    fn an_override_stored_before_places_still_applies(cx: &mut TestAppContext) {
        cx.update(|app| {
            gpui_kit::init(app);
            let stored = Overrides::from([
                ("view.sidebar".into(), Some("mod-shift-r".into())),
                ("view.appearance".into(), Some("mod-shift-l".into())),
                ("diff.toggle".into(), None),
            ]);
            install(&stored, app);
            assert_eq!(
                resolved("mod-shift-r", &[KEY_CONTEXT], app),
                Some("view.sidebar")
            );
            assert_eq!(
                resolved("mod-shift-l", &[KEY_CONTEXT], app),
                Some("view.appearance")
            );
            assert_eq!(resolved("mod-d", &[KEY_CONTEXT], app), None);
        });
    }

    #[gpui_kit::test]
    fn ctrl_tab_is_recorded_only_for_the_recent_threads(cx: &mut TestAppContext) {
        cx.update(|app| {
            let find = |id: &str| SHORTCUTS.iter().copied().find(|item| item.id == id);
            let recent = find("thread.recent.next").unwrap();
            let key = Keystroke::parse("ctrl-tab").unwrap();
            assert_eq!(capture(recent, &key).as_deref(), Ok("ctrl-tab"));
            assert!(capture(find("chat.new").unwrap(), &key).is_err());
            assert_eq!(
                effective(&Overrides::new(), app)["thread.recent.next"],
                None
            );
            // Ctrl+Tab is taken by the next thread until that one gives it up.
            assert!(validate(recent, "ctrl-tab", &Overrides::new(), app).is_err());
            let freed = Overrides::from([("thread.next".into(), None)]);
            assert_eq!(validate(recent, "ctrl-tab", &freed, app), Ok(()));
            let chosen = Overrides::from([
                ("thread.next".into(), None),
                ("thread.recent.next".into(), Some("ctrl-tab".into())),
            ]);
            assert_eq!(
                effective(&chosen, app)["thread.recent.next"],
                Some("ctrl-tab")
            );
        });
    }

    #[gpui_kit::test]
    fn a_chosen_key_beats_the_default_of_a_newer_shortcut(cx: &mut TestAppContext) {
        cx.update(|app| {
            let chosen = Overrides::from([("chat.new".into(), Some("mod-t".into()))]);
            let keys = effective(&chosen, app);
            assert_eq!(keys["chat.new"], Some("mod-t"));
            assert_eq!(keys["rightPanel.new"], None);
            assert_eq!(keys["diff.toggle"], Some("mod-d"));
        });
    }

    #[gpui_kit::test]
    fn terminal_guard_preserves_shell_input_without_removing_workspace_hints(
        cx: &mut TestAppContext,
    ) {
        cx.update(|app| {
            let target = find("chat.new");
            // Compile and verify the Ctrl-platform rule even on macOS CI.
            let key = Keystroke::parse("ctrl-shift-r").unwrap();
            let workspace = KeyContext::parse(KEY_CONTEXT).unwrap();
            let terminal = KeyContext::parse(TERMINAL_CONTEXT).unwrap();
            let input = KeyBinding::new("ctrl-shift-r", edit::Paste, Some(TERMINAL_CONTEXT));
            let keymap = Keymap::new(vec![
                input,
                KeyBinding::new("ctrl-shift-r", NewChat, Some(KEY_CONTEXT)),
                guard(target, "ctrl-shift-r", TERMINAL_CONTEXT, app).unwrap(),
            ]);
            let keys = [key];
            let (app_bindings, _) =
                keymap.bindings_for_input(&keys, std::slice::from_ref(&workspace));
            assert!(app_bindings[0].action().partial_eq(&NewChat));
            let (terminal_bindings, _) = keymap.bindings_for_input(&keys, &[workspace, terminal]);
            assert_eq!(terminal_bindings.len(), 1);
            assert!(terminal_bindings[0].action().partial_eq(&edit::Paste));
            assert_eq!(keymap.bindings_for_action(&NewChat).count(), 1);
        });
    }

    #[gpui_kit::test]
    fn a_focused_terminal_keeps_the_keys_of_both_searches(cx: &mut TestAppContext) {
        cx.update(|app| {
            gpui_kit::init(app);
            install(&Overrides::default(), app);
            let workspace = KeyContext::parse(KEY_CONTEXT).unwrap();
            let terminal = KeyContext::parse(TERMINAL_CONTEXT).unwrap();
            for item in SHORTCUTS {
                if !matches!(item.id, "filePicker.toggle" | "projectSearch.toggle") {
                    continue;
                }
                let key = keystroke(item.default, app).unwrap();
                let keymap = app.key_bindings();
                let keymap = keymap.borrow();
                let opens = |contexts: &[KeyContext]| {
                    keymap
                        .bindings_for_input(std::slice::from_ref(&key), contexts)
                        .0
                        .first()
                        .is_some_and(|binding| binding.action().partial_eq(item.action))
                };
                assert!(opens(std::slice::from_ref(&workspace)), "{}", item.id);
                assert!(
                    !opens(&[workspace.clone(), terminal.clone()]),
                    "{}",
                    item.id
                );
            }
        });
    }
}
