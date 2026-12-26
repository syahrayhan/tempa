//! Explicit local transfer for a typed, versioned UI-only settings allowlist.
use super::portable_interface::Interface;
use super::*;
use crate::keybindings::Shortcut;
use gpui_kit::component::input::Textarea;
use gpui_kit::{
    ClipboardItem,
    component::{Disableable as _, ThemeMode},
};
use perihelion_engine::{ChatWidth, CustomTheme, DiffLayout, KeyRule, read_rule, rule_entry};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The shortcuts of the first version that could export a preset, with their keys then.
const FIRST_KEYS: [(&str, &str); 9] = [
    ("chat.new", "mod-n"),
    ("app.commandPalette", "mod-k"),
    ("app.settings", "mod-,"),
    ("view.sidebar", "mod-\\"),
    ("view.files", "mod-b"),
    ("view.terminal", "mod-j"),
    ("view.browser", "mod-shift-b"),
    ("view.sideChat", "mod-;"),
    ("view.appearance", "mod-shift-l"),
];
/// Room for a key and a condition of every command.
const PRESET_MAX_BYTES: usize = 32 * 1024;
/// Stands for any theme of the user's own when comparing; never exported.
const CUSTOM: &str = "custom";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PortablePreset {
    version: u8,
    theme_preset: String,
    /// The theme each mode shows. Older versions wrote only `theme_preset`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    theme_light: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    theme_dark: Option<String>,
    dark_mode: bool,
    font_size: u16,
    mono_font_size: u16,
    always_reduce_motion: bool,
    /// The width in pixels, as older versions wrote it; only read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chat_width: Option<u16>,
    default_diff_layout: DiffLayout,
    keybindings: crate::keybindings::Overrides,
    /// Every rule of the commands one key in `keybindings` can't describe, as the file
    /// writes them. Older versions have no such field and take an export without it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rules: Vec<serde_json::Value>,
    /// Commands with a key of the preset that can't be used here.
    #[serde(skip)]
    left_out: BTreeSet<&'static str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interface: Option<Interface>,
}

impl PortablePreset {
    fn from_settings(settings: &AppSettings, custom: &[CustomTheme], cx: &App) -> Self {
        let shown = |dark| {
            let id = theme::theme_for(settings, custom, dark);
            if id.starts_with(theme::CUSTOM_PREFIX) {
                CUSTOM.to_owned()
            } else {
                theme::ThemePreset::from_id(id).id().to_owned()
            }
        };
        let rules = crate::keybindings_file::with_stored(&settings.keybindings, cx);
        let keys = crate::keybindings::effective(&rules);
        let exported: crate::keybindings::Overrides = (crate::keybindings::SHORTCUTS.iter())
            .filter(|item| keys[item.id].as_deref() != item.default_chord())
            .map(|item| (item.id.to_owned(), keys[item.id].clone()))
            .collect();
        // Whether `exported` alone gives the command's rules back.
        let plain = |item: &Shortcut| {
            let key = keys[item.id].as_deref();
            match crate::keybindings::rules_of(*item, &rules).as_slice() {
                [] => true,
                [rule] if crate::keybindings::is_off(rule) => {
                    key.is_none() && Some(rule.chord.as_str()) == item.default_chord()
                }
                [rule] => {
                    crate::keybindings::is_default_when(*item, rule)
                        && key == Some(rule.chord.as_str())
                        && !exported.iter().any(|(other, taken)| {
                            other != item.id
                                && taken.as_deref() == key
                                && !(item.sends() && other.starts_with("composer.send"))
                        })
                }
                _ => false,
            }
        };
        let listed = (crate::keybindings::SHORTCUTS.iter())
            .filter(|item| !plain(item))
            .flat_map(|item| crate::keybindings::rules_of(*item, &rules))
            .map(rule_entry)
            .collect();
        Self {
            version: 1,
            theme_preset: shown(settings.dark_mode),
            theme_light: Some(shown(false)),
            theme_dark: Some(shown(true)),
            dark_mode: settings.dark_mode,
            font_size: settings.font_size.clamp(11, 20),
            mono_font_size: settings.mono_font_size.clamp(10, 18),
            always_reduce_motion: settings.always_reduce_motion,
            chat_width: None,
            default_diff_layout: settings.default_diff_layout,
            interface: Some(Interface::from_settings(settings)),
            keybindings: exported,
            rules: listed,
            left_out: BTreeSet::new(),
        }
    }

    /// The rules [`Self::rules`] lists; `None` when one can't be read.
    fn listed(&self) -> Option<Vec<KeyRule>> {
        (self.rules.iter())
            .map(|entry| read_rule(entry).ok())
            .collect()
    }

    /// The keys of the preset as rules of the file, and the commands whose whole list
    /// of rules it gives.
    fn wanted(&self) -> (Vec<KeyRule>, BTreeSet<&'static str>) {
        let mut listed = self.listed().unwrap_or_default();
        let ids: BTreeSet<_> = (listed.iter())
            .filter_map(|rule| Some(crate::keybindings::item_for(&rule.command)?.id))
            .collect();
        let mut plain = self.keybindings.clone();
        plain.retain(|id, _| !ids.contains(id.as_str()));
        listed.extend(crate::keybindings::rules_from(&plain).0);
        (listed, ids)
    }

    fn import_keys(&self, engine: &Engine, cx: &mut App) -> Result<(), String> {
        let (rules, listed) = self.wanted();
        crate::keybindings_file::import(engine, &rules, &listed, &self.left_out, cx)
    }

    /// Takes out the keys that can't be used here, each on its own, and notes whose
    /// they were: the rest of the preset still applies.
    fn leave_out_keys(&mut self, cx: &App) -> Result<(), &'static str> {
        const UNKNOWN: &str = "The preset contains an unknown shortcut action.";
        let shortcut = |id: &str| {
            (crate::keybindings::SHORTCUTS.iter())
                .find(|item| item.id == id)
                .ok_or(UNKNOWN)
        };
        let mut listed = BTreeSet::new();
        let mut kept = Vec::new();
        let rules = self
            .listed()
            .ok_or("The preset has an unreadable shortcut.")?;
        for (rule, entry) in rules.into_iter().zip(std::mem::take(&mut self.rules)) {
            let item = crate::keybindings::item_for(&rule.command).ok_or(UNKNOWN)?;
            listed.insert(item.id);
            if crate::keybindings::is_off(&rule)
                || crate::keybindings::acceptable(item, &rule.chord, cx)
            {
                kept.push(entry);
            } else {
                self.left_out.insert(item.id);
            }
        }
        self.rules = kept;
        // What `rules` lists is not read from `keybindings` again, even with every
        // rule of it left out: that key would pass no check.
        (self.keybindings).retain(|id, _| !listed.contains(id.as_str()));
        // A key of `keybindings` alone can't be shared, nor take the default of a
        // command the preset says nothing of. Which commands give theirs up depends on
        // the defaults of the version that wrote it.
        let current: Vec<_> = (crate::keybindings::SHORTCUTS.iter())
            .map(|item| (item.id, item.default))
            .collect();
        let mut seen: Vec<(Shortcut, String)> = Vec::new();
        let mut refused = Vec::new();
        for (id, chord) in &self.keybindings {
            let item = *shortcut(id)?;
            let Some(chord) = chord else { continue };
            let named = |defaults: &[(&str, &str)]| {
                defaults.iter().all(|(other, key)| {
                    key != chord
                        || *other == item.id
                        || self.keybindings.contains_key(*other)
                        || listed.contains(other)
                })
            };
            let twice = seen.iter().any(|(other, taken)| {
                taken == chord
                    && !(other.sends() && item.sends())
                    && other.place.overlaps(item.place)
            });
            if twice
                || !(named(&current) || named(&FIRST_KEYS))
                || !crate::keybindings::acceptable(item, chord, cx)
            {
                refused.push(item.id);
            } else {
                seen.push((item, chord.clone()));
            }
        }
        for id in refused {
            self.keybindings.remove(id);
            self.left_out.insert(id);
        }
        self.keybindings.retain(|id, chord| {
            !crate::keybindings::SHORTCUTS
                .iter()
                .any(|action| action.id == id && chord.as_deref() == action.default_chord())
        });
        Ok(())
    }

    /// What leaves the device: custom themes stay local, so the default theme
    /// stands in for one.
    fn shared(mut self) -> Self {
        let halves = [&mut self.theme_light, &mut self.theme_dark];
        for id in halves.into_iter().flatten().chain([&mut self.theme_preset]) {
            if id == CUSTOM {
                *id = theme::ThemePreset::default().id().to_owned();
            }
        }
        self
    }

    fn decode(raw: &str, cx: &App) -> Result<Self, &'static str> {
        if raw.len() > PRESET_MAX_BYTES {
            return Err("The preset is too large.");
        }
        // Do not echo any untrusted text (including unknown fields) to UI or logs.
        let mut preset: Self = serde_json::from_str(raw).map_err(
            |_| "Invalid Perihelion preset. Use a JSON preset exported from Perihelion.",
        )?;
        if preset.version != 1 {
            return Err("This preset version is not supported.");
        }
        preset.interface = preset.interface.map(Interface::clamped);
        for id in [&mut preset.theme_light, &mut preset.theme_dark]
            .into_iter()
            .flatten()
            .chain([&mut preset.theme_preset])
        {
            *id = perihelion_engine::current_theme_id(id).to_owned();
        }
        // The default theme of older versions.
        if preset.theme_preset == "tempa-forge" {
            preset.theme_preset = theme::ThemePreset::PerihelionForge.id().to_owned();
        }
        if !theme::ThemePreset::all()
            .iter()
            .any(|theme| theme.id() == preset.theme_preset)
        {
            return Err("The preset has an unsupported theme.");
        }
        let theme = theme::ThemePreset::from_id(&preset.theme_preset);
        if !theme.has_both_modes() && preset.dark_mode != theme.default_mode().is_dark() {
            return Err("The preset's theme and color mode don't match.");
        }
        for (dark, half) in [
            (false, &mut preset.theme_light),
            (true, &mut preset.theme_dark),
        ] {
            let has = |id: &str| {
                theme::ThemePreset::all()
                    .iter()
                    .any(|theme| theme.id() == id)
                    && {
                        let (light, night) = theme::theme_modes(id, &[]);
                        if dark { night } else { light }
                    }
            };
            match half {
                Some(id) if !has(id) => return Err("The preset has an unsupported theme."),
                Some(_) => {}
                // An older preset: its theme where it has the mode.
                None => {
                    let id = if has(&preset.theme_preset) {
                        preset.theme_preset.clone()
                    } else {
                        theme::ThemePreset::default().id().to_owned()
                    };
                    *half = Some(id);
                }
            }
        }
        if !(11..=20).contains(&preset.font_size)
            || !(10..=18).contains(&preset.mono_font_size)
            || preset
                .chat_width
                .is_some_and(|width| !(640..=1200).contains(&width))
        {
            return Err("The preset contains an unsupported font size or chat width.");
        }
        preset.leave_out_keys(cx)?;
        Ok(preset)
    }

    fn apply(&self, settings: &mut AppSettings) {
        // A single-mode theme is picked for its mode, never as the base theme.
        let preset = theme::ThemePreset::from_id(&self.theme_preset);
        settings.theme_preset = if preset.has_both_modes() {
            preset
        } else {
            theme::ThemePreset::default()
        }
        .id()
        .to_owned();
        settings.dark_mode = self.dark_mode;
        // The preset names its mode, so the system's must not replace it.
        settings.follow_system_appearance = false;
        let base = settings.theme_preset.clone();
        let own = |half: &Option<String>| half.clone().filter(|id| *id != base);
        settings.theme_light = own(&self.theme_light);
        settings.theme_dark = own(&self.theme_dark);
        settings.font_size = self.font_size;
        settings.mono_font_size = self.mono_font_size;
        settings.always_reduce_motion = self.always_reduce_motion;
        if let Some(width) = self.chat_width {
            settings.message_width = ChatWidth::nearest(width);
        }
        settings.default_diff_layout = self.default_diff_layout;
        settings.keybindings.retain(|id, _| {
            !crate::keybindings::SHORTCUTS
                .iter()
                .any(|action| action.id == id)
        });
        settings.keybindings.extend(self.keybindings.clone());
        if let Some(interface) = &self.interface {
            interface.apply(settings);
        }
    }

    fn changes(&self, before: &Self) -> Vec<String> {
        let mut rows = Vec::new();
        macro_rules! summarize {
            ($field:ident, $label:literal, $display:expr) => {
                if before.$field != self.$field {
                    let display = $display;
                    rows.push(format!(
                        "{}: {} → {}",
                        $label,
                        display(&before.$field),
                        display(&self.$field)
                    ));
                }
            };
        }
        let name = |id: &Option<String>| match id.as_deref() {
            Some(CUSTOM) | None => "Custom theme",
            Some(id) => theme::ThemePreset::from_id(id).label(),
        };
        summarize!(theme_light, "Light theme", name);
        summarize!(theme_dark, "Dark theme", name);
        summarize!(dark_mode, "Color mode", |mode: &bool| if *mode {
            "Dark"
        } else {
            "Light"
        });
        summarize!(font_size, "Interface font size", |v: &u16| *v);
        summarize!(mono_font_size, "Monospace font size", |v: &u16| *v);
        if let (Some(width), Some(old)) = (self.chat_width, &before.interface) {
            let new = ChatWidth::nearest(width);
            if new != old.message_width {
                rows.push(format!(
                    "Chat width: {} → {}",
                    old.message_width.label(),
                    new.label()
                ));
            }
        }
        summarize!(always_reduce_motion, "Reduced motion", |v: &bool| if *v {
            "Always reduce"
        } else {
            "Follow system"
        });
        summarize!(
            default_diff_layout,
            "Default diff layout",
            |v: &DiffLayout| v.label()
        );
        if let (Some(old), Some(new)) = (&before.interface, &self.interface) {
            rows.extend(new.changes(old));
        }
        // What each action ends up with: a choice also takes its key from another action.
        let ((old_rules, _), (new_rules, listed)) = (before.wanted(), self.wanted());
        let (old, new) = (
            crate::keybindings::effective(&old_rules),
            crate::keybindings::effective(&new_rules),
        );
        for action in crate::keybindings::SHORTCUTS {
            let show = |chord: Option<&str>| {
                chord.map_or_else(
                    || "Unassigned".to_owned(),
                    crate::keybindings::display_chord,
                )
            };
            let (old, new) = (
                show(old[action.id].as_deref()),
                show(new[action.id].as_deref()),
            );
            let mine = crate::keybindings::rules_of(*action, &new_rules);
            if self.left_out.contains(action.id) {
                // The key itself is the preset's text, so it is not shown.
                rows.push(format!(
                    "{}: a shortcut can't be used here and is left out",
                    action.label
                ));
                if mine.is_empty() {
                    continue;
                }
            }
            if old != new {
                rows.push(format!("{}: {old} → {new}", action.label));
            } else if listed.contains(action.id)
                && !crate::keybindings_file::same_keys(
                    &crate::keybindings::rules_of(*action, &old_rules),
                    &mine,
                )
            {
                rows.push(format!("{}: shortcuts change", action.label));
            }
        }
        rows
    }
}

struct Preview {
    target: PortablePreset,
    before: PortablePreset,
    /// Whether the mode followed the system, which a preset does not say.
    followed_system: bool,
    changes: Vec<String>,
}

pub(super) struct PortablePanel {
    input: Entity<TextareaState>,
    preview: Option<Preview>,
}

impl PortablePanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        Self {
            input: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(3, 6)
                    .placeholder("Paste Perihelion preset JSON")
            }),
            preview: None,
        }
    }
}

impl PortablePanel {
    /// Whether a pasted preset waits to be applied.
    pub(super) fn typed(&self, cx: &App) -> bool {
        self.preview.is_some() || !self.input.read(cx).value().trim().is_empty()
    }
}

impl SettingsView {
    fn preview_portable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.portable.preview = None;
        self.status = None;
        let result = (|| {
            let target = PortablePreset::decode(&self.portable.input.read(cx).value(), cx)?;
            let latest = self
                .engine
                .settings()
                .map_err(|_| "Could not read local settings.")?;
            let custom = self.engine.custom_themes().unwrap_or_default();
            let before = PortablePreset::from_settings(&latest, &custom, cx);
            let mut changes = target.changes(&before);
            // The preset names a mode, which ends following the system.
            if latest.follow_system_appearance {
                changes.retain(|row| !row.starts_with("Color mode: "));
                let mode = if target.dark_mode { "Dark" } else { "Light" };
                changes.insert(0, format!("Color mode: System → {mode}"));
            }
            Ok::<_, &'static str>(Preview {
                target,
                before,
                followed_system: latest.follow_system_appearance,
                changes,
            })
        })();
        match result {
            Ok(preview) => {
                self.notice = None;
                // Clear the paste buffer after parsing; keep only the typed, allowlisted preview.
                self.portable
                    .input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.portable.preview = Some(preview);
            }
            Err(error) => self.notice = Some(error.into()),
        }
        cx.notify();
    }

    fn apply_portable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self
            .portable
            .preview
            .take()
            .filter(|preview| !preview.changes.is_empty())
        else {
            return;
        };
        let result = (|| {
            let latest = self
                .engine
                .settings()
                .map_err(|_| "Could not read local settings.")?;
            let custom = self.engine.custom_themes().unwrap_or_default();
            if PortablePreset::from_settings(&latest, &custom, cx) != preview.before
                || latest.follow_system_appearance != preview.followed_system
            {
                return Err(
                    "Settings changed since the preview. Paste the preset again to review changes.",
                );
            }
            // Preserve every non-allowlisted field from current persistence. The preview
            // decoded the target; without today's defaults it would not pass again.
            let latest = self
                .engine
                .update_settings(|latest| {
                    // Shortcuts go into keybindings.json, below.
                    let stored = latest.keybindings.clone();
                    preview.target.apply(latest);
                    latest.keybindings = stored;
                })
                .map_err(|_| "Could not save the preset.")?;
            preview
                .target
                .import_keys(&self.engine, cx)
                .map_err(|_| "Applied, but keybindings.json could not be written.")?;
            self.settings = latest.clone();
            self.saved_settings = latest;
            crate::motion_preference::choose(self.settings.always_reduce_motion, cx);
            let mode = if self.settings.dark_mode {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            theme::apply_settings(&self.settings, &custom, mode, Some(window), cx);
            theme::apply_typography(self.settings.font_size, self.settings.mono_font_size, cx);
            cx.emit(SettingsEvent::PortableAppearanceChanged(Box::new(
                self.settings.clone(),
            )));
            Ok::<_, &'static str>(())
        })();
        match result {
            Ok(()) => {
                self.notice = None;
                self.status = Some("Preset applied on this device.".into());
            }
            Err(error) => self.notice = Some(error.into()),
        }
        cx.notify();
    }

    pub(super) fn render_portable(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = self.look(cx);
        let preview = self.portable.preview.as_ref();
        let mut body = v_flex().p_4().gap_2()
            .child(div().text_sm().child("Move appearance and workspace shortcuts between Perihelion installs. Does not include account, project, permission, or provider data. Custom themes stay local."))
            .child(h_flex().child(Button::new("copy-portable-preferences").outline().small().label("Copy preset JSON").on_click(cx.listener(|this, _, _, cx| {
                let custom = this.engine.custom_themes().unwrap_or_default();
                let result = this.engine.settings().ok().and_then(|latest| serde_json::to_string_pretty(&PortablePreset::from_settings(&latest, &custom, cx).shared()).ok());
                match result {
                    Some(json) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(json));
                        this.status = Some("Preset copied. Paste into a local file to keep it.".into());
                        this.notice = None;
                    }
                    None => this.notice = Some("Could not read local settings.".into()),
                }
                cx.notify();
            }))));
        if let Some(preview) = preview {
            body = body.child(div().font_semibold().child("Review changes"));
            if preview.changes.is_empty() {
                body = body.child(div().text_sm().child("These preferences already match."));
            } else {
                body = body.children(
                    preview
                        .changes
                        .iter()
                        .map(|line| div().text_sm().child(line.clone())),
                );
            }
            body = body.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("apply-portable-preferences")
                            .primary()
                            .small()
                            .label("Apply preset")
                            .disabled(preview.changes.is_empty())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.apply_portable(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("cancel-portable-preferences")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.portable.preview = None;
                                cx.notify();
                            })),
                    ),
            );
        } else {
            body = body.child(Textarea::new(&self.portable.input).p_1()).child(
                h_flex().child(
                    Button::new("preview-portable-preferences")
                        .outline()
                        .small()
                        .label("Preview import")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.preview_portable(window, cx)),
                        ),
                ),
            );
        }
        section_with_action(
            &look,
            Group::Portable.title(),
            None,
            card(&look, vec![body.into_any_element()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{base::Root, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn preset_uses_only_the_ui_allowlist_and_rejects_conflicts(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|app| {
            let mut settings = AppSettings {
                custom_title_instructions: "PRIVATE_TITLE".into(),
                permission_rules: "PRIVATE_RULE".into(),
                default_provider_id: Some("PRIVATE_PROVIDER".into()),
                ..AppSettings::default()
            };
            settings.custom_theme_colors.accent = "PRIVATE_COLOR".into();
            settings.keybindings.insert(
                "PRIVATE_UNSUPPORTED_ACTION".into(),
                Some("PRIVATE_UNSUPPORTED_CHORD".into()),
            );
            settings.keybindings.insert("chat.new".into(), None);
            let preset = PortablePreset::from_settings(&settings, &[], app);
            let json = serde_json::to_string(&preset).unwrap();
            assert!(!json.contains("PRIVATE"));
            assert_eq!(PortablePreset::decode(&json, app).unwrap(), preset);
            let mut unknown = serde_json::to_value(&preset).unwrap();
            unknown["permission_rules"] = "PRIVATE_RULE".into();
            assert!(PortablePreset::decode(&unknown.to_string(), app).is_err());
            assert!(PortablePreset::decode(&"x".repeat(PRESET_MAX_BYTES + 1), app).is_err());
            // A key that can't be taken is left out, and only it.
            for invalid in ["mod-q", "mod-b", "malformed"] {
                let mut invalid_preset = preset.clone();
                invalid_preset.chat_width = Some(800);
                invalid_preset
                    .keybindings
                    .insert("chat.new".into(), Some(invalid.into()));
                let json = serde_json::to_string(&invalid_preset).unwrap();
                let read = PortablePreset::decode(&json, app).unwrap();
                assert!(!read.keybindings.contains_key("chat.new"), "{invalid}");
                assert_eq!(read.left_out, BTreeSet::from(["chat.new"]), "{invalid}");
                assert_eq!(read.chat_width, Some(800));
                let rows = read.changes(&preset);
                assert!(
                    rows.iter().any(|row| row.ends_with("is left out")),
                    "{rows:?}"
                );
            }
            // Older versions had other defaults: `mod-d` was free, `mod-\\` the sidebar's.
            for (key, gave_up) in [("mod-d", None), ("mod-\\", Some("view.sidebar"))] {
                let mut older = preset.clone();
                older
                    .keybindings
                    .insert("chat.new".into(), Some(key.into()));
                older
                    .keybindings
                    .extend(gave_up.map(|id| (id.to_owned(), None)));
                let older = serde_json::to_string(&older).unwrap();
                assert!(PortablePreset::decode(&older, app).is_ok(), "{key}");
            }
            let mut wild = preset.clone();
            wild.interface.as_mut().unwrap().appearance_contrast = 5000;
            let wild = serde_json::to_string(&wild).unwrap();
            let read = PortablePreset::decode(&wild, app).unwrap();
            assert_eq!(read.interface.unwrap().appearance_contrast, 200);
            let mut future = preset.clone();
            future.version = 2;
            assert!(PortablePreset::decode(&serde_json::to_string(&future).unwrap(), app).is_err());
            let mut target = preset;
            target.interface.as_mut().unwrap().message_width = ChatWidth::Wide;
            let mut expect = settings.clone();
            expect.message_width = ChatWidth::Wide;
            expect.follow_system_appearance = false;
            // Importing stops following the system's appearance.
            settings.follow_system_appearance = true;
            target.apply(&mut settings);
            assert_eq!(settings, expect);
        });
    }

    #[gpui_kit::test]
    fn settings_preset_previews_without_writing_and_applies_only_when_confirmed(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let before = AppSettings {
            permission_rules: "private value".into(),
            ..AppSettings::default()
        };
        engine.save_settings(&before).unwrap();
        cx.update(gpui_kit::init);
        let mut opened = None;
        let mut preset = String::new();
        let handle = cx.open_window(gpui_kit::size(px(1200.), px(3400.)), |window, app| {
            let view = app.new(|cx| {
                let mut view = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                view.open_group(Group::Portable, window, cx);
                view
            });
            opened = Some(view.clone());
            let input = view.read(app).portable.input.clone();
            let mut target = PortablePreset::from_settings(&before, &[], app);
            target.always_reduce_motion = true;
            target.interface.as_mut().unwrap().message_width = ChatWidth::Wide;
            // The first version named the browser's shortcut to free `mod-shift-b`; it is
            // today's default, so the preview leaves it out.
            target.keybindings.extend([
                ("view.files".to_owned(), Some("mod-shift-b".to_owned())),
                ("view.browser".to_owned(), Some("mod-shift-j".to_owned())),
            ]);
            preset = serde_json::to_string(&target).unwrap();
            input.update(app, |input, cx| input.set_value(preset.clone(), window, cx));
            Root::new(view, window, app)
        });
        let view = opened.unwrap();
        cx.run_until_parked();
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            window.click("copy-portable-preferences", app);
            let copy = app
                .read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap();
            assert!(!copy.contains("private"));
            assert_eq!(
                PortablePreset::decode(&copy, app).unwrap().interface,
                Some(Interface::from_settings(&before))
            );
            window.render_frame(app);
            window.click("preview-portable-preferences", app);
            let changes = &view.read(app).portable.preview.as_ref().unwrap().changes;
            // The preset names a mode, so the system's no longer decides.
            assert!(
                changes[0].starts_with("Color mode: System → "),
                "{changes:?}"
            );
            // `mod-shift-b` is another action's today, which loses it.
            assert!(
                changes.iter().any(|row| row.ends_with("→ Unassigned")),
                "{changes:?}"
            );
            assert_eq!(engine.settings().unwrap(), before);
            assert!(!app.reduce_motion());
            // Applying ends "System", so a change of it since the preview is refused.
            let mut fixed = before.clone();
            fixed.follow_system_appearance = false;
            engine.save_settings(&fixed).unwrap();
            window.render_frame(app);
            window.click("apply-portable-preferences", app);
            assert_eq!(engine.settings().unwrap(), fixed);
            engine.save_settings(&before).unwrap();
            view.update(app, |view, cx| {
                view.portable
                    .input
                    .update(cx, |input, cx| input.set_value(preset, window, cx));
                view.preview_portable(window, cx);
            });
            window.render_frame(app);
            window.click("apply-portable-preferences", app);
            assert!(app.reduce_motion());
            let mut after = before.clone();
            after.message_width = ChatWidth::Wide;
            after.always_reduce_motion = true;
            after.follow_system_appearance = false;
            assert_eq!(engine.settings().unwrap(), after);
            let keys = crate::keybindings::effective(crate::keybindings_file::rules(app));
            assert_eq!(keys["view.files"].as_deref(), Some("mod-shift-b"));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_preset_carries_the_theme_of_each_mode(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|app| {
            let of = |settings: &AppSettings, app: &App| {
                PortablePreset::from_settings(settings, &[], app)
            };
            let mut one_dark = AppSettings::default();
            theme::pick_theme(&mut one_dark, &[], "one-dark", None);
            let mine = of(&one_dark, app).shared();
            assert_eq!(mine.theme_dark.as_deref(), Some("one-dark"));
            assert_eq!(mine.theme_light.as_deref(), Some("perihelion"));
            let perihelion = of(&AppSettings::default(), app);
            assert_eq!(
                perihelion.changes(&mine),
                ["Dark theme: One Dark → Perihelion"]
            );
            let mut applied = one_dark.clone();
            PortablePreset::decode(&serde_json::to_string(&mine).unwrap(), app)
                .unwrap()
                .apply(&mut applied);
            assert_eq!(applied.theme_preset, "perihelion");
            assert_eq!(applied.theme_dark.as_deref(), Some("one-dark"));

            // A preset written before the themes were paired.
            let old = r#"{"version":1,"theme_preset":"one-dark","dark_mode":true,
                "font_size":16,"mono_font_size":13,"always_reduce_motion":false,
                "chat_width":736,"default_diff_layout":"unified","keybindings":{}}"#
                .replace(
                    r#""unified""#,
                    &serde_json::to_string(&DiffLayout::default()).unwrap(),
                );
            let old = PortablePreset::decode(&old, app).unwrap();
            assert_eq!(old.theme_dark.as_deref(), Some("one-dark"));
            assert_eq!(old.theme_light.as_deref(), Some("perihelion"));
            // Its chat width in pixels becomes the nearest choice.
            let mut wide = old.clone();
            wide.chat_width = Some(1200);
            let mut applied = AppSettings::default();
            wide.apply(&mut applied);
            assert_eq!(applied.message_width, ChatWidth::Wide);

            // One written when the app was called Tempa.
            let now = serde_json::to_string(&mine).unwrap();
            let old = now.replace("\"perihelion\"", "\"tempa\"");
            assert_ne!(old, now);
            assert_eq!(PortablePreset::decode(&old, app).unwrap(), mine);

            // A custom theme stays local and is still reported as replaced.
            let custom = [CustomTheme {
                id: "mine".into(),
                name: "PRIVATE".into(),
                dark: Some(perihelion_engine::default_theme_colors(true)),
                ..CustomTheme::default()
            }];
            let mut own = AppSettings::default();
            theme::pick_theme(&mut own, &custom, "custom:mine", None);
            let before = PortablePreset::from_settings(&own, &custom, app);
            assert_eq!(
                perihelion.changes(&before),
                ["Dark theme: Custom theme → Perihelion"]
            );
            let exported = serde_json::to_string(&before.shared()).unwrap();
            assert!(!exported.contains("custom") && !exported.contains("mine\""));
        });
    }

    #[gpui_kit::test]
    fn what_settings_allows_survives_an_export_and_an_import(cx: &mut gpui_kit::TestAppContext) {
        use crate::keybindings_file;
        cx.update(gpui_kit::init);
        cx.update(|app| {
            let load = |text: &str, app: &mut App| {
                let dir = tempfile::tempdir().unwrap();
                let engine = Engine::in_memory(dir.path()).unwrap();
                std::fs::write(keybindings_file::path(&engine), text).unwrap();
                let text = perihelion_engine::keybindings_text(&keybindings_file::path(&engine));
                keybindings_file::apply(&engine, text, app);
                (dir, engine)
            };
            let export = |app: &App| {
                let preset = PortablePreset::from_settings(&AppSettings::default(), &[], app);
                serde_json::to_string(&preset).unwrap()
            };
            let in_force = |app: &App| {
                let rules = keybindings_file::rules(app);
                (crate::keybindings::SHORTCUTS.iter())
                    .map(|item| {
                        let key = crate::keybindings::effective(rules)[item.id].clone();
                        let when = crate::keybindings::shown_when(*item, rules);
                        (item.id, key, when)
                    })
                    .collect::<Vec<_>>()
            };
            for rules in [
                // Two send keys on one key, as Settings lets them.
                r#"[{"key":"mod+shift+j","command":"composer.sendAlternate","when":"composerFocus && turnRunning"},
                    {"key":"mod+shift+j","command":"composer.sendBackground","when":"composerFocus && draftThreadRoute"}]"#,
                // One key, told apart by a condition.
                r#"[{"key":"mod+g","command":"diff.toggle","when":"terminalFocus"},
                    {"key":"mod+g","command":"chat.new"}]"#,
                // A default key with a condition of its own, taken elsewhere.
                r#"[{"key":"mod+b","command":"view.files","when":"terminalFocus"},
                    {"key":"mod+b","command":"diff.toggle"}]"#,
                // Another command's default key, only in the terminal.
                r#"[{"key":"mod+k","command":"diff.toggle","when":"terminalFocus"}]"#,
                // A condition edited and put back leaves two equal ones.
                r#"[{"key":"mod+g","command":"diff.toggle"},{"key":"mod+g","command":"chat.new"}]"#,
                // Only the condition changed.
                r#"[{"key":"mod+n","command":"chat.new","when":"!terminalFocus"}]"#,
            ] {
                let (_dir, engine) = load(rules, app);
                let (wanted, json) = (in_force(app), export(app));
                let preset = PortablePreset::decode(&json, app)
                    .unwrap_or_else(|error| panic!("{error} {rules} {json}"));
                // On the same device nothing is rewritten.
                let file = keybindings_file::path(&engine);
                let before = std::fs::read_to_string(&file).unwrap();
                preset.import_keys(&engine, app).unwrap();
                assert_eq!(std::fs::read_to_string(&file).unwrap(), before, "{rules}");
                // On another one the same keys and conditions come out.
                let (_other, engine) = load("[]", app);
                preset.import_keys(&engine, app).unwrap();
                assert_eq!(in_force(app), wanted, "{rules} {json}");
            }
            // An export of an older version, which had no conditions.
            let (_dir, engine) = load(
                r#"[{"key":"mod+j","command":"view.terminal","when":"!terminalFocus"}]"#,
                app,
            );
            let old = r#"{"version":1,"theme_preset":"one-dark","dark_mode":true,
                "font_size":16,"mono_font_size":13,"always_reduce_motion":false,"chat_width":736,
                "default_diff_layout":"unified","keybindings":{"chat.new":"mod-\\","view.sidebar":null}}"#
                .replace(
                    r#""unified""#,
                    &serde_json::to_string(&DiffLayout::default()).unwrap(),
                );
            let old = PortablePreset::decode(&old, app).unwrap();
            old.import_keys(&engine, app).unwrap();
            let rules = keybindings_file::rules(app);
            let keys = crate::keybindings::effective(rules);
            assert_eq!(keys["chat.new"].as_deref(), Some("mod-\\"));
            assert_eq!(keys["view.sidebar"], None);
            // A condition it says nothing about stays.
            let terminal = crate::keybindings::item_for("view.terminal").unwrap();
            assert_eq!(
                crate::keybindings::shown_when(terminal, rules),
                perihelion_engine::When::parse("!terminalFocus")
            );
        });
    }

    #[gpui_kit::test]
    fn every_command_keeps_all_its_keys_through_an_export(cx: &mut gpui_kit::TestAppContext) {
        use crate::keybindings_file::{self, Edit};
        cx.update(gpui_kit::init);
        cx.update(|app| {
            let fresh = |app: &mut App| {
                let dir = tempfile::tempdir().unwrap();
                let engine = Engine::in_memory(dir.path()).unwrap();
                let text = perihelion_engine::keybindings_text(&keybindings_file::path(&engine));
                keybindings_file::apply(&engine, text, app);
                (dir, engine)
            };
            for item in crate::keybindings::SHORTCUTS {
                let (_dir, engine) = fresh(app);
                // Save the condition as shown, then add a key, as Settings does.
                if item.default_chord().is_some() {
                    let edit = Edit::When {
                        old: None,
                        when: item.default_when(),
                    };
                    keybindings_file::change(&engine, *item, edit, app).unwrap();
                }
                for chord in ["mod-f13", "mod-f14"] {
                    let edit = Edit::Add {
                        chord: chord.into(),
                        when: item.default_when(),
                    };
                    keybindings_file::change(&engine, *item, edit, app).unwrap();
                }
                let keys = |app: &App| {
                    crate::keybindings::rules_of(*item, keybindings_file::rules(app))
                        .into_iter()
                        .map(|rule| (rule.chord.clone(), rule.when.clone()))
                        .collect::<Vec<_>>()
                };
                let wanted = keys(app);
                let preset = PortablePreset::from_settings(&AppSettings::default(), &[], app);
                let json = serde_json::to_string(&preset).unwrap();
                let read = PortablePreset::decode(&json, app)
                    .unwrap_or_else(|error| panic!("{}: {error} {json}", item.id));
                assert!(read.left_out.is_empty(), "{} {json}", item.id);
                let (_other, engine) = fresh(app);
                read.import_keys(&engine, app).unwrap();
                assert_eq!(keys(app), wanted, "{} {json}", item.id);
            }
            // One key of a list that can't be taken: the others still come.
            let (_dir, engine) = fresh(app);
            let mut preset = PortablePreset::from_settings(&AppSettings::default(), &[], app);
            preset.rules = ["mod+q", "mod+f13"]
                .map(|key| serde_json::json!({"key": key, "command": "chat.new"}))
                .into();
            let read =
                PortablePreset::decode(&serde_json::to_string(&preset).unwrap(), app).unwrap();
            assert_eq!(read.left_out, BTreeSet::from(["chat.new"]));
            read.import_keys(&engine, app).unwrap();
            let keys = crate::keybindings::effective(keybindings_file::rules(app));
            assert_eq!(keys["chat.new"].as_deref(), Some("mod-f13"));

            // With none of the list left, its `keybindings` entry doesn't get in either.
            let (_dir, engine) = fresh(app);
            preset.rules.truncate(1);
            (preset.keybindings).insert("chat.new".into(), Some("mod-q".into()));
            let read =
                PortablePreset::decode(&serde_json::to_string(&preset).unwrap(), app).unwrap();
            assert_eq!(read.left_out, BTreeSet::from(["chat.new"]));
            read.import_keys(&engine, app).unwrap();
            assert!(keybindings_file::rules(app).is_empty());
        });
    }
}
