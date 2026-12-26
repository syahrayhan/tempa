//! The user's rules of `keybindings.json` as the app has them now, and the changes Settings
//! makes to the file.

use gpui_kit::{App, Global};
use perihelion_engine::{
    Engine, KEYBINDINGS_FILE, KeyRule, When, change_keybindings, keybindings_text,
    parse_keybindings, read_rule, rule_entry,
};
use serde_json::Value;
use std::collections::BTreeSet;

use crate::keybindings::{self, Overrides, Shortcut};

/// The file's text, or that there is none, or why it can't be read.
pub(crate) type Text = Result<Option<String>, String>;

struct Loaded {
    text: Text,
    /// The file's rules, after any shortcuts that could not move into it yet.
    rules: Vec<KeyRule>,
    problems: Vec<String>,
    /// Goes up with each change, so a window says a new problem once.
    generation: u64,
}

impl Global for Loaded {}

pub(crate) fn path(engine: &Engine) -> std::path::PathBuf {
    engine.data_dir().join(KEYBINDINGS_FILE)
}

pub(crate) fn rules(cx: &App) -> &[KeyRule] {
    cx.try_global::<Loaded>().map_or(&[], |it| &it.rules)
}

pub(crate) fn generation(cx: &App) -> u64 {
    cx.try_global::<Loaded>().map_or(0, |it| it.generation)
}

/// What is wrong with the file, rule by rule.
pub(crate) fn problems(cx: &App) -> Vec<String> {
    let Some(loaded) = cx.try_global::<Loaded>() else {
        return Vec::new();
    };
    let rejected = (loaded.rules.iter()).filter_map(keybindings::rejected);
    loaded.problems.iter().cloned().chain(rejected).collect()
}

/// `stored` shortcuts of the settings, ahead of the file's rules.
pub(crate) fn with_stored(stored: &Overrides, cx: &App) -> Vec<KeyRule> {
    let mut all = keybindings::rules_from(stored).0;
    all.extend_from_slice(rules(cx));
    all
}

/// The commands whose shortcuts the user changed, by their labels.
pub(crate) fn customized(cx: &App) -> Vec<&'static str> {
    (keybindings::SHORTCUTS.iter())
        .filter(|item| !keybindings::rules_of(**item, rules(cx)).is_empty())
        .map(|item| item.label)
        .collect()
}

/// Takes the user's rules for every command back out of the file.
pub(crate) fn reset_all(engine: &Engine, cx: &mut App) -> Result<(), String> {
    if customized(cx).is_empty() {
        return Ok(());
    }
    change_keybindings(&path(engine), |entries| {
        entries.retain(|entry| {
            !read_rule(entry).is_ok_and(|rule| keybindings::item_for(&rule.command).is_some())
        });
        Ok(())
    })?;
    apply(engine, keybindings_text(&path(engine)), cx);
    Ok(())
}

/// Whether two lists of one command's rules give the same keys under the same conditions.
pub(crate) fn same_keys(a: &[&KeyRule], b: &[&KeyRule]) -> bool {
    let keys = |rules: &[&KeyRule]| -> Vec<_> {
        (rules.iter())
            .map(|rule| (rule.chord.clone(), rule.when.clone()))
            .collect()
    };
    keys(a) == keys(b)
}

/// Puts the keys of a preset into the file. A command whose keys stay keeps its rules, as
/// does one in `left_out` that the preset gives no other key. Of a command in `listed`
/// the preset gives every rule, of any other one key.
pub(crate) fn import(
    engine: &Engine,
    wanted: &[KeyRule],
    listed: &BTreeSet<&str>,
    left_out: &BTreeSet<&str>,
    cx: &mut App,
) -> Result<(), String> {
    let (now, next) = (
        keybindings::effective(rules(cx)),
        keybindings::effective(wanted),
    );
    let changed: Vec<&str> = (keybindings::SHORTCUTS.iter())
        .filter(|item| {
            let mine = keybindings::rules_of(**item, wanted);
            if left_out.contains(item.id) && mine.is_empty() {
                false
            } else if listed.contains(item.id) {
                !same_keys(&keybindings::rules_of(**item, rules(cx)), &mine)
            } else {
                now[item.id] != next[item.id]
            }
        })
        .map(|item| item.id)
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    change_keybindings(&path(engine), |entries| {
        entries.retain(|entry| {
            !read_rule(entry).is_ok_and(|rule| changed.contains(&canonical(&rule.command).as_str()))
        });
        entries.extend(
            (wanted.iter())
                .filter(|rule| changed.contains(&canonical(&rule.command).as_str()))
                .map(rule_entry),
        );
        Ok(())
    })?;
    apply(engine, keybindings_text(&path(engine)), cx);
    Ok(())
}

/// Reads the file and binds its keys, unless the app has done so.
pub(crate) fn load(engine: &Engine, cx: &mut App) {
    if !cx.has_global::<Loaded>() {
        apply(engine, keybindings_text(&path(engine)), cx);
    }
}

/// [`apply`] for a reading started at `since`, a [`generation`]: one that a change has
/// overtaken is older than the file, and the next reading has it right.
pub(crate) fn apply_reading(engine: &Engine, since: u64, text: Text, cx: &mut App) {
    if generation(cx) == since {
        apply(engine, text, cx);
    }
}

/// Takes `text` of the file if it is not the one in force.
pub(crate) fn apply(engine: &Engine, mut text: Text, cx: &mut App) {
    if cx.try_global::<Loaded>().is_some_and(|it| it.text == text) {
        return;
    }
    let (stored, send) = match engine.settings() {
        Ok(settings) => (settings.keybindings, settings.send_shortcut),
        Err(error) => {
            log::warn!("reading the stored shortcuts failed: {error}");
            Default::default()
        }
    };
    let (mut waiting, moved) = keybindings::rules_from(&stored);
    let mut file = parse_keybindings(text.clone());
    if !moved.is_empty() {
        match move_stored(engine, &waiting, &moved) {
            Ok(()) => {
                text = keybindings_text(&path(engine));
                file = parse_keybindings(text.clone());
                waiting.clear();
            }
            // They keep working from the settings until the file can take them.
            Err(error) => file.problems.push(error),
        }
    }
    waiting.extend(file.rules);
    let generation = generation(cx) + 1;
    cx.set_global(Loaded {
        text,
        rules: waiting,
        problems: file.problems,
        generation,
    });
    let rules = rules(cx).to_vec();
    keybindings::install_for(&rules, send, cx);
    cx.refresh_windows();
}

/// Writes the shortcuts the settings still hold into the file, once. A command the file
/// already has rules for keeps the file's.
fn move_stored(engine: &Engine, rules: &[KeyRule], moved: &[String]) -> Result<(), String> {
    if !rules.is_empty() {
        change_keybindings(&path(engine), |entries| {
            let has: Vec<String> = (entries.iter())
                .filter_map(|entry| read_rule(entry).ok())
                .map(|rule| canonical(&rule.command))
                .collect();
            entries.extend(
                (rules.iter())
                    .filter(|rule| !has.contains(&canonical(&rule.command)))
                    .map(rule_entry),
            );
            Ok(())
        })?;
    }
    engine
        .update_settings(|settings| settings.keybindings.retain(|id, _| !moved.contains(id)))
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn canonical(command: &str) -> String {
    keybindings::item_for(command)
        .map_or(command, |item| item.id)
        .to_owned()
}

/// A change Settings makes to the rules of one command. `old` is the rule of the row, `None`
/// for a row that shows a default.
pub(crate) enum Edit {
    Key {
        old: Option<KeyRule>,
        chord: String,
    },
    When {
        old: Option<KeyRule>,
        when: Option<When>,
    },
    Add {
        chord: String,
        when: Option<When>,
    },
    /// Takes the rule of the row out, so the default is back once none is left.
    Remove {
        old: KeyRule,
    },
    Unassign {
        old: Option<KeyRule>,
    },
    Reset,
}

/// Makes `edit` to the file as it is now, and takes the result into use.
pub(crate) fn change(
    engine: &Engine,
    item: Shortcut,
    edit: Edit,
    cx: &mut App,
) -> Result<(), String> {
    change_keybindings(&path(engine), |entries| edit_entries(entries, item, edit))?;
    apply(engine, keybindings_text(&path(engine)), cx);
    Ok(())
}

const CHANGED: &str = "keybindings.json changed. Try again.";

fn edit_entries(entries: &mut Vec<Value>, item: Shortcut, edit: Edit) -> Result<(), String> {
    let ours = |entry: &Value| {
        read_rule(entry)
            .ok()
            .filter(|rule| canonical(&rule.command) == item.id)
    };
    let command = keybindings::command_name(item.id).to_owned();
    let entry = |chord: &str, when: Option<When>| {
        rule_entry(&KeyRule {
            command: command.clone(),
            chord: chord.to_owned(),
            when,
        })
    };
    let at = |entries: &[Value], old: &KeyRule| {
        entries
            .iter()
            .position(|entry| ours(entry).as_ref() == Some(old))
            .ok_or_else(|| CHANGED.to_owned())
    };
    let default_when = item.default_when();
    // A row that shows a default has no rule of its own yet.
    let fresh = |entries: &[Value]| {
        if entries.iter().any(|entry| ours(entry).is_some()) {
            return Err(CHANGED.to_owned());
        }
        Ok(())
    };
    let defaults = |when: &Option<When>| -> Vec<Value> {
        (item.default_chord().into_iter())
            .chain(item.also.iter().copied())
            .map(|chord| entry(chord, when.clone()))
            .collect()
    };
    match edit {
        Edit::Key { old: None, chord } => {
            fresh(entries)?;
            entries.push(entry(&chord, default_when));
        }
        Edit::Key {
            old: Some(old),
            chord,
        } => {
            let ix = at(entries, &old)?;
            let when = if keybindings::is_off(&old) {
                default_when
            } else {
                old.when
            };
            rewrite(&mut entries[ix], entry(&chord, when));
        }
        Edit::When { old: None, when } => {
            fresh(entries)?;
            entries.extend(defaults(&when));
        }
        Edit::When {
            old: Some(old),
            when,
        } => {
            let ix = at(entries, &old)?;
            rewrite(&mut entries[ix], entry(&old.chord, when));
        }
        Edit::Add { chord, when } => {
            if !entries.iter().any(|entry| ours(entry).is_some()) {
                entries.extend(defaults(&default_when));
            }
            entries.retain(|entry| !ours(entry).is_some_and(|rule| keybindings::is_off(&rule)));
            entries.push(entry(&chord, when));
        }
        Edit::Remove { old } => {
            entries.remove(at(entries, &old)?);
        }
        Edit::Unassign { old } => {
            let others = (entries.iter())
                .filter_map(ours)
                .filter(|rule| !keybindings::is_off(rule))
                .count();
            match old {
                Some(old) if others > 1 => {
                    entries.remove(at(entries, &old)?);
                }
                _ => {
                    entries.retain(|entry| ours(entry).is_none());
                    if let Some(default) = item.default_chord() {
                        entries.push(entry(default, Some(keybindings::never())));
                    }
                }
            }
        }
        Edit::Reset => entries.retain(|entry| ours(entry).is_none()),
    }
    Ok(())
}

/// Puts the rule's parts into `entry`, keeping whatever else the user wrote there.
fn rewrite(entry: &mut Value, rule: Value) {
    let (Some(entry), Value::Object(mut rule)) = (entry.as_object_mut(), rule) else {
        return;
    };
    for name in ["key", "when"] {
        match rule.remove(name) {
            Some(value) => {
                entry.insert(name.to_owned(), value);
            }
            None => {
                entry.remove(name);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keybindings::effective;
    use gpui_kit::TestAppContext;

    fn engine() -> (tempfile::TempDir, Engine) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        (dir, engine)
    }

    fn write(engine: &Engine, text: &str) {
        std::fs::write(path(engine), text).unwrap();
    }

    fn entries(engine: &Engine) -> Vec<Value> {
        serde_json::from_str(&std::fs::read_to_string(path(engine)).unwrap()).unwrap()
    }

    fn reload(engine: &Engine, cx: &mut App) {
        apply(engine, keybindings_text(&path(engine)), cx);
    }

    /// The command `key` runs with the focus on the innermost of `contexts`.
    fn runs(key: &str, contexts: &[&str], cx: &App) -> Option<&'static str> {
        keybindings::action_for(key, contexts, cx)
    }

    #[gpui_kit::test]
    fn a_reading_older_than_a_change_is_dropped(cx: &mut TestAppContext) {
        let (_dir, engine) = engine();
        cx.update(|app| {
            gpui_kit::init(app);
            write(&engine, "[]");
            apply(&engine, keybindings_text(&path(&engine)), app);
            // The poll has read, and Settings writes before the poll's text arrives.
            let (since, old) = (generation(app), keybindings_text(&path(&engine)));
            let item = keybindings::item_for("chat.new").unwrap();
            let chord = "mod-shift-r".to_owned();
            change(&engine, item, Edit::Key { old: None, chord }, app).unwrap();
            apply_reading(&engine, since, old, app);
            assert_eq!(rules(app).len(), 1);
            // A reading with no change in between counts.
            let since = generation(app);
            apply_reading(&engine, since, Ok(Some("[]".into())), app);
            assert!(rules(app).is_empty());
        });
    }

    #[gpui_kit::test]
    fn stored_shortcuts_move_into_the_file_once(cx: &mut TestAppContext) {
        let (_dir, engine) = engine();
        engine
            .update_settings(|settings| {
                settings.keybindings = [
                    ("view.sidebar", Some("mod-shift-r")),
                    ("chat.new", None),
                    ("diff.toggle", Some("mod-shift-y")),
                    ("future.command", None),
                ]
                .map(|(id, key)| (id.to_owned(), key.map(str::to_owned)))
                .into();
            })
            .unwrap();
        // The file already decides about one of them.
        write(
            &engine,
            r#"[{"key":"mod+shift+i","command":"diff.toggle"}]"#,
        );
        cx.update(|app| {
            gpui_kit::init(app);
            load(&engine, app);
            let keys = effective(rules(app));
            assert_eq!(keys["view.sidebar"].as_deref(), Some("mod-shift-r"));
            assert_eq!(keys["chat.new"], None);
            assert_eq!(keys["diff.toggle"].as_deref(), Some("mod-shift-i"));
            let left = engine.settings().unwrap().keybindings;
            assert_eq!(left.keys().collect::<Vec<_>>(), ["future.command"]);
            assert_eq!(entries(&engine).len(), 3);
            assert!(entries(&engine).iter().any(|entry| {
                entry["command"] == "sidebar.toggle" && entry["key"] == "mod+shift+r"
            }));
            reset_all(&engine, app).unwrap();
            reload(&engine, app);
            assert_eq!(entries(&engine).len(), 0);
            assert_eq!(
                effective(rules(app))["view.sidebar"].as_deref(),
                Some("mod-b")
            );
        });
    }

    #[gpui_kit::test]
    fn an_unreadable_file_means_defaults_and_is_not_touched(cx: &mut TestAppContext) {
        let (_dir, engine) = engine();
        engine
            .update_settings(|settings| {
                settings
                    .keybindings
                    .insert("view.sidebar".into(), Some("mod-shift-r".into()));
            })
            .unwrap();
        write(&engine, "[{oops");
        cx.update(|app| {
            gpui_kit::init(app);
            load(&engine, app);
            assert!(problems(app)[0].contains("default shortcuts"));
            // The stored shortcut keeps working and waits for a file that can be read.
            let keys = effective(rules(app));
            assert_eq!(keys["view.sidebar"].as_deref(), Some("mod-shift-r"));
            assert_eq!(keys["diff.toggle"].as_deref(), Some("mod-d"));
            assert!(!engine.settings().unwrap().keybindings.is_empty());
            assert_eq!(std::fs::read_to_string(path(&engine)).unwrap(), "[{oops");
            write(&engine, "[]");
            reload(&engine, app);
            assert!(problems(app).is_empty());
            assert!(engine.settings().unwrap().keybindings.is_empty());
            assert_eq!(entries(&engine).len(), 1);
        });
    }

    #[gpui_kit::test]
    fn the_last_rule_that_fits_wins_and_conditions_hold(cx: &mut TestAppContext) {
        let (_dir, engine) = engine();
        write(
            &engine,
            r#"[
              {"key":"mod+g","command":"diff.toggle"},
              {"key":"mod+g","command":"terminal.toggle","when":"terminalOpen && !terminalFocus"},
              {"key":"mod+shift+y","command":"diff.toggle","when":"!terminalFocus"},
              {"key":"mod+enter","command":"thread.settle","when":"composerFocus"},
              {"key":"x","command":"chat.new"},
              {"key":"mod+shift+u","command":"chat.find","when":"nothingKnown"},
              {"key":"mod+c","command":"usage.open"},
              {"key":"mod+shift+i","command":"terminal.unknown"}
            ]"#,
        );
        cx.update(|app| {
            gpui_kit::init(app);
            load(&engine, app);
            let window: &[&str] = &["Perihelion"];
            let open: &[&str] = &["Perihelion terminalOpen"];
            let inside: &[&str] = &["Perihelion terminalOpen", "PerihelionTerminal"];
            let message: &[&str] = &["Perihelion", "PerihelionComposer", "Input"];
            let field: &[&str] = &["Perihelion", "Input"];
            assert_eq!(runs("mod-g", window, app), Some("diff.toggle"));
            assert_eq!(runs("mod-g", open, app), Some("view.terminal"));
            assert_eq!(runs("mod-g", inside, app), Some("diff.toggle"));
            // Both rules of one command work, and its default went.
            assert_eq!(runs("mod-shift-y", window, app), Some("diff.toggle"));
            assert_eq!(runs("mod-d", window, app), None);
            assert_eq!(runs("mod-enter", message, app), Some("thread.settle"));
            assert_eq!(runs("mod-enter", window, app), None);
            // A key that types stays with a field and a terminal.
            assert_eq!(runs("x", window, app), Some("chat.new"));
            assert_eq!(runs("x", field, app), None);
            assert_eq!(runs("x", inside, app), None);
            // A name nobody knows never holds.
            assert_eq!(runs("mod-shift-u", window, app), None);
            // What cannot be used is named, and stays in the file.
            let problems = problems(app);
            assert_eq!(problems.len(), 2, "{problems:?}");
            assert!(problems.iter().any(|it| it.contains("terminal.unknown")));
            assert!(problems.iter().any(|it| it.contains("Usage: Toggle")));
            // A change on disk takes effect without a restart.
            write(&engine, "[]");
            reload(&engine, app);
            assert_eq!(runs("mod-d", window, app), Some("diff.toggle"));
            assert_eq!(runs("mod-g", open, app), None);
        });
    }

    #[gpui_kit::test]
    fn settings_edits_keep_what_the_user_wrote(cx: &mut TestAppContext) {
        let (_dir, engine) = engine();
        write(
            &engine,
            r#"[{"key":"mod+1","command":"script.lint.run","note":"mine"}]"#,
        );
        let item = |id| keybindings::item_for(id).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            load(&engine, app);
            // The condition of a default row carries its further keys.
            let when = When::parse("!terminalFocus && !previewOpen");
            change(
                &engine,
                item("chat.new"),
                Edit::When { old: None, when },
                app,
            )
            .unwrap();
            let own: Vec<KeyRule> = keybindings::rules_of(item("chat.new"), rules(app))
                .into_iter()
                .cloned()
                .collect();
            assert_eq!(own.len(), 2);
            let chord = "mod-shift-y".to_owned();
            let old = Some(own[0].clone());
            change(&engine, item("chat.new"), Edit::Key { old, chord }, app).unwrap();
            // The row is gone by now.
            let stale = Edit::Unassign {
                old: Some(own[0].clone()),
            };
            assert!(change(&engine, item("chat.new"), stale, app).is_err());
            let old = Some(own[1].clone());
            change(&engine, item("chat.new"), Edit::Unassign { old }, app).unwrap();
            let keys = effective(rules(app));
            assert_eq!(keys["chat.new"].as_deref(), Some("mod-shift-y"));
            assert_eq!(entries(&engine)[0]["note"], "mine");
            assert_eq!(
                entries(&engine)[1]["when"],
                "!terminalFocus && !previewOpen"
            );
            change(&engine, item("chat.new"), Edit::Reset, app).unwrap();
            assert_eq!(entries(&engine).len(), 1);
            let chord = "mod-shift-y".to_owned();
            let when = item("chat.new").default_when();
            change(&engine, item("chat.new"), Edit::Add { chord, when }, app).unwrap();
            assert_eq!(keybindings::rules_of(item("chat.new"), rules(app)).len(), 3);
            // Taking the rules out one by one brings the default back.
            while let Some(old) = keybindings::rules_of(item("chat.new"), rules(app)).pop() {
                let old = old.clone();
                change(&engine, item("chat.new"), Edit::Remove { old }, app).unwrap();
            }
            assert!(keybindings::rules_of(item("chat.new"), rules(app)).is_empty());
        });
    }
}
