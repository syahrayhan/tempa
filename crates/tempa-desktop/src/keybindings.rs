//! The action allowlist and GPUI bindings shared by startup and the shortcut editor.
use std::collections::BTreeMap;

use gpui_kit::component::input as edit;
use gpui_kit::{
    Action, App, KeyBinding, KeyBindingContextPredicate, Keystroke, Menu, MenuItem, OsAction,
    Unbind,
};

use crate::workspace::{
    ChangeTheme, CloseTab, CloseWindow, ComposerMode, CopyPullRequest, CopyPullRequestNumber,
    CycleAppearance, FocusNextArea, FocusPreviousArea, JumpThread1, JumpThread2, JumpThread3,
    JumpThread4, JumpThread5, JumpThread6, JumpThread7, JumpThread8, JumpThread9, KEY_CONTEXT,
    MinimizeWindow, NavigateBack, NavigateForward, NewChat, NewLocalChat, NewPanelTab,
    NewScratchChat, NextThread, OpenCommandPalette, OpenFilePicker, OpenProjectSearch,
    OpenSettings, OpenUsage, PreviousThread, QuitApp, RecentThreadNext, RecentThreadPrevious,
    ReopenClosedPanel, StopTurn, ToggleAppearance, ToggleBrowser, ToggleDetails, ToggleDiff,
    ToggleFileExplorer, TogglePanelSize, ToggleRightPanel, ToggleSideChat, ToggleSidebar,
    ToggleTerminal, UndoThreadAction, ZoomWindow,
};

pub(crate) type Overrides = BTreeMap<String, Option<String>>;

#[derive(Clone, Copy)]
pub(crate) struct Shortcut {
    pub id: &'static str,
    pub label: &'static str,
    pub default: &'static str,
    pub action: &'static dyn Action,
}

pub(crate) const SHORTCUTS: &[Shortcut] = &[
    Shortcut {
        id: "chat.new",
        label: "New Chat",
        default: "mod-n",
        action: &NewChat,
    },
    Shortcut {
        id: "chat.newLocal",
        label: "New Chat in Current Project",
        default: "mod-shift-n",
        action: &NewLocalChat,
    },
    Shortcut {
        id: "chat.newWithoutProject",
        label: "New Chat Without Project",
        default: "mod-alt-n",
        action: &NewScratchChat,
    },
    Shortcut {
        id: "app.commandPalette",
        label: "Command Palette",
        default: "mod-k",
        action: &OpenCommandPalette,
    },
    Shortcut {
        id: "filePicker.toggle",
        label: "Go to File",
        default: "mod-p",
        action: &OpenFilePicker,
    },
    Shortcut {
        id: "projectSearch.toggle",
        label: "Search Project Contents",
        default: "mod-shift-f",
        action: &OpenProjectSearch,
    },
    Shortcut {
        id: "usage.open",
        label: "Usage",
        default: "mod-u",
        action: &OpenUsage,
    },
    Shortcut {
        id: "app.settings",
        label: "Settings",
        default: "mod-,",
        action: &OpenSettings,
    },
    Shortcut {
        id: "view.sidebar",
        label: "Toggle Sidebar",
        default: "mod-b",
        action: &ToggleSidebar,
    },
    Shortcut {
        id: "view.files",
        label: "Toggle File Explorer",
        default: "mod-\\",
        action: &ToggleFileExplorer,
    },
    Shortcut {
        id: "view.terminal",
        label: "Toggle Terminal",
        default: "mod-j",
        action: &ToggleTerminal,
    },
    Shortcut {
        id: "view.browser",
        label: "Toggle Browser",
        default: "mod-shift-j",
        action: &ToggleBrowser,
    },
    Shortcut {
        id: "threadPanel.toggle",
        label: "Toggle Thread Details",
        default: "mod-shift-b",
        action: &ToggleDetails,
    },
    Shortcut {
        id: "rightPanel.toggle",
        label: "Toggle Right Panel",
        default: "mod-alt-b",
        action: &ToggleRightPanel,
    },
    Shortcut {
        id: "rightPanel.toggleMaximized",
        label: "Maximize Right Panel",
        default: "mod-alt-e",
        action: &TogglePanelSize,
    },
    Shortcut {
        id: "rightPanel.new",
        label: "New Panel Tab",
        default: "mod-t",
        action: &NewPanelTab,
    },
    Shortcut {
        id: "diff.toggle",
        label: "Toggle Diff",
        default: "mod-d",
        action: &ToggleDiff,
    },
    Shortcut {
        id: "view.sideChat",
        label: "Toggle Side Chat",
        default: "mod-;",
        action: &ToggleSideChat,
    },
    Shortcut {
        id: "view.appearance",
        label: "Toggle Appearance",
        default: "mod-shift-l",
        action: &ToggleAppearance,
    },
    Shortcut {
        id: "composer.mode",
        label: "Composer: Mode",
        default: "mod-shift-a",
        action: &ComposerMode,
    },
    Shortcut {
        id: "thread.next",
        label: "Next Thread",
        default: "ctrl-tab",
        action: &NextThread,
    },
    Shortcut {
        id: "thread.previous",
        label: "Previous Thread",
        default: "ctrl-shift-tab",
        action: &PreviousThread,
    },
    // Unbound by default, as in T3. These two may also take Ctrl+Tab.
    Shortcut {
        id: "thread.recent.next",
        label: "Recent Threads: Next",
        default: "",
        action: &RecentThreadNext,
    },
    Shortcut {
        id: "thread.recent.previous",
        label: "Recent Threads: Previous",
        default: "",
        action: &RecentThreadPrevious,
    },
    Shortcut {
        id: "thread.jump.1",
        label: "Jump to Thread 1",
        default: "mod-1",
        action: &JumpThread1,
    },
    Shortcut {
        id: "thread.jump.2",
        label: "Jump to Thread 2",
        default: "mod-2",
        action: &JumpThread2,
    },
    Shortcut {
        id: "thread.jump.3",
        label: "Jump to Thread 3",
        default: "mod-3",
        action: &JumpThread3,
    },
    Shortcut {
        id: "thread.jump.4",
        label: "Jump to Thread 4",
        default: "mod-4",
        action: &JumpThread4,
    },
    Shortcut {
        id: "thread.jump.5",
        label: "Jump to Thread 5",
        default: "mod-5",
        action: &JumpThread5,
    },
    Shortcut {
        id: "thread.jump.6",
        label: "Jump to Thread 6",
        default: "mod-6",
        action: &JumpThread6,
    },
    Shortcut {
        id: "thread.jump.7",
        label: "Jump to Thread 7",
        default: "mod-7",
        action: &JumpThread7,
    },
    Shortcut {
        id: "thread.jump.8",
        label: "Jump to Thread 8",
        default: "mod-8",
        action: &JumpThread8,
    },
    Shortcut {
        id: "thread.jump.9",
        label: "Jump to Thread 9",
        default: "mod-9",
        action: &JumpThread9,
    },
    Shortcut {
        id: "thread.stop",
        label: "Stop Turn",
        default: "escape",
        action: &StopTurn,
    },
    Shortcut {
        id: "thread.copyReference",
        label: "Copy Link or Thread",
        default: "mod-shift-c",
        action: &CopyPullRequest,
    },
    Shortcut {
        id: "pullRequest.copyNumber",
        label: "Copy Number",
        default: "mod-shift-k",
        action: &CopyPullRequestNumber,
    },
    Shortcut {
        id: "navigation.back",
        label: "Go Back",
        default: "mod-[",
        action: &NavigateBack,
    },
    Shortcut {
        id: "navigation.forward",
        label: "Go Forward",
        default: "mod-]",
        action: &NavigateForward,
    },
    Shortcut {
        id: "theme.select",
        label: "Change Theme",
        default: "mod-alt-a",
        action: &ChangeTheme,
    },
    Shortcut {
        id: "appearance.cycle",
        label: "Cycle Appearance",
        default: "mod-alt-shift-a",
        action: &CycleAppearance,
    },
    Shortcut {
        id: "thread.undo",
        label: "Undo Thread Action",
        default: "mod-z",
        action: &UndoThreadAction,
    },
    Shortcut {
        id: "workspace.focusNext",
        label: "Focus Next Area",
        default: "f6",
        action: &FocusNextArea,
    },
    Shortcut {
        id: "workspace.focusPrevious",
        label: "Focus Previous Area",
        default: "shift-f6",
        action: &FocusPreviousArea,
    },
    Shortcut {
        id: "rightPanel.reopen",
        label: "Reopen Closed Panel Tab",
        default: "mod-shift-t",
        action: &ReopenClosedPanel,
    },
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
        key => shown + &key.to_ascii_uppercase(),
    }
}

impl Shortcut {
    /// The key it has unless the user changes it; some start without one.
    pub(crate) fn default_chord(self) -> Option<&'static str> {
        Some(self.default).filter(|chord| !chord.is_empty())
    }

    /// Ctrl+Tab, with or without Shift, for the recent-thread switcher: it
    /// stays open while Ctrl is held.
    fn takes(self, chord: &str) -> bool {
        self.id.starts_with("thread.recent.") && matches!(chord, "ctrl-tab" | "ctrl-shift-tab")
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

const TERMINAL_CONTEXT: &str = "TempaTerminal";
/// End of input, and swapping two letters.
const SHELL_KEYS: [&str; 2] = ["mod-d", "mod-t"];

fn has_context(binding: &KeyBinding, name: &str) -> bool {
    matches!(binding.predicate().as_deref(), Some(KeyBindingContextPredicate::Identifier(id)) if id.as_ref() == name)
}

fn owned(binding: &KeyBinding) -> bool {
    (has_context(binding, KEY_CONTEXT)
        && SHORTCUTS
            .iter()
            .any(|item| item.action.partial_eq(binding.action())))
        || (has_context(binding, TERMINAL_CONTEXT)
            && binding
                .action()
                .as_any()
                .downcast_ref::<Unbind>()
                .is_some_and(|unbind| {
                    SHORTCUTS
                        .iter()
                        .any(|item| item.action.name() == unbind.0.as_ref())
                }))
}

fn terminal_guard(item: Shortcut, chord: &str, cx: &App) -> Option<KeyBinding> {
    KeyBinding::load(
        chord,
        Box::new(Unbind(item.action.name().into())),
        Some(
            KeyBindingContextPredicate::parse(TERMINAL_CONTEXT)
                .unwrap()
                .into(),
        ),
        false,
        None,
        cx,
    )
    .ok()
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
    // Every configurable action shares the Tempa workspace. A known local editor,
    // menu, or input binding can be a descendant of it. Refuse overlaps rather than
    // relying on dispatch precedence or replacing the existing local behavior.
    keymap
        .bindings()
        .find(|binding| {
            !owned(binding)
                && binding
                    .match_keystrokes(std::slice::from_ref(&key))
                    .is_some()
        })
        .map(|binding| {
            let scope = binding.predicate().map_or_else(
                || "the app".to_owned(),
                |context| match context.to_string().as_str() {
                    "Input" | "Textarea" => "text inputs".to_owned(),
                    "TempaTerminal" => "the terminal".to_owned(),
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
                SHORTCUTS
                    .iter()
                    .filter(customized)
                    .any(|other| other.id != item.id && keys[other.id] == keys[item.id])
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
    if let Some(other) = SHORTCUTS
        .iter()
        .find(|other| other.id != item.id && keys[other.id] == Some(chord))
    {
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
pub(crate) fn install(overrides: &Overrides, cx: &mut App) {
    let keys = effective(overrides, cx);
    let keymap = cx.key_bindings();
    let mut bindings: Vec<_> = keymap
        .borrow()
        .bindings()
        .filter(|binding| !owned(binding))
        .cloned()
        .collect();
    let workspace: std::rc::Rc<_> = KeyBindingContextPredicate::parse(KEY_CONTEXT)
        .unwrap()
        .into();
    for item in SHORTCUTS {
        let Some(chord) = keys[item.id] else { continue };
        let chord_string = native_chord(chord);
        if let Ok(binding) = KeyBinding::load(
            &chord_string,
            item.action.boxed_clone(),
            Some(workspace.clone()),
            false,
            None,
            cx,
        ) {
            bindings.push(binding);
        }
        // On Ctrl platforms a remap could consume readline, shell or editor keys
        // that a terminal handles as raw input. Only mask our changed action there,
        // and the defaults a shell can't do without.
        // Usage and the two searches never open from a terminal, as in T3: Ctrl+U clears
        // its line, Ctrl+P is the previous command.
        if matches!(
            item.id,
            "usage.open" | "filePicker.toggle" | "projectSearch.toggle"
        ) || (cfg!(not(target_os = "macos"))
            && (chord != item.default || SHELL_KEYS.contains(&chord)))
        {
            bindings.extend(terminal_guard(*item, &chord_string, cx));
        }
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    refresh_menus(cx);
}

fn refresh_menus(cx: &App) {
    cx.set_menus(vec![
        Menu::new("Tempa").items([
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::action("Quit Tempa", QuitApp),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Chat", NewChat),
            MenuItem::separator(),
            MenuItem::action("Close Tab", CloseTab),
            MenuItem::action("Close Window", CloseWindow),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", edit::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", edit::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", edit::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", edit::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", edit::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", edit::SelectAll, OsAction::SelectAll),
        ]),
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
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", MinimizeWindow),
            MenuItem::action("Zoom", ZoomWindow),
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

    #[test]
    fn default_shortcuts_never_collide() {
        let mut defaults: Vec<_> = SHORTCUTS
            .iter()
            .filter_map(|item| item.default_chord())
            .collect();
        let bound = defaults.len();
        defaults.sort_unstable();
        defaults.dedup();
        assert_eq!(defaults.len(), bound);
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
            let target = SHORTCUTS[0];
            // Compile and verify the Ctrl-platform rule even on macOS CI.
            let key = Keystroke::parse("ctrl-shift-r").unwrap();
            let workspace = KeyContext::parse(KEY_CONTEXT).unwrap();
            let terminal = KeyContext::parse(TERMINAL_CONTEXT).unwrap();
            let input = KeyBinding::new("ctrl-shift-r", edit::Paste, Some(TERMINAL_CONTEXT));
            let keymap = Keymap::new(vec![
                input,
                KeyBinding::new("ctrl-shift-r", NewChat, Some(KEY_CONTEXT)),
                terminal_guard(target, "ctrl-shift-r", app).unwrap(),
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
