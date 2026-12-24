//! Explicit local transfer for a typed, versioned UI-only settings allowlist.
use super::*;
use gpui_kit::component::input::Textarea;
use gpui_kit::{
    ClipboardItem,
    component::{Disableable as _, ThemeMode},
};
use serde::{Deserialize, Serialize};
use tempa_engine::DiffLayout;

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
const PRESET_MAX_BYTES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PortablePreset {
    version: u8,
    theme_preset: String,
    dark_mode: bool,
    font_size: u16,
    mono_font_size: u16,
    always_reduce_motion: bool,
    chat_width: u16,
    default_diff_layout: DiffLayout,
    keybindings: crate::keybindings::Overrides,
}

impl PortablePreset {
    fn from_settings(settings: &AppSettings, cx: &App) -> Self {
        let theme_preset = theme::ThemePreset::from_id(&settings.theme_preset);
        let keys = crate::keybindings::effective(&settings.keybindings, cx);
        Self {
            version: 1,
            theme_preset: theme_preset.id().to_owned(),
            // Most themes have one appearance.
            dark_mode: if theme_preset.has_both_modes() {
                settings.dark_mode
            } else {
                theme_preset.default_mode().is_dark()
            },
            font_size: settings.font_size.clamp(11, 20),
            mono_font_size: settings.mono_font_size.clamp(10, 18),
            always_reduce_motion: settings.always_reduce_motion,
            chat_width: settings.chat_width.clamp(640, 1200),
            default_diff_layout: settings.default_diff_layout,
            keybindings: crate::keybindings::SHORTCUTS
                .iter()
                .filter_map(|shortcut| {
                    let effective = keys[shortcut.id];
                    (effective != Some(shortcut.default))
                        .then(|| (shortcut.id.to_owned(), effective.map(str::to_owned)))
                })
                .collect(),
        }
    }

    fn decode(raw: &str, cx: &App) -> Result<Self, &'static str> {
        if raw.len() > PRESET_MAX_BYTES {
            return Err("The preset is too large.");
        }
        // Do not echo any untrusted text (including unknown fields) to UI or logs.
        let mut preset: Self = serde_json::from_str(raw)
            .map_err(|_| "Invalid Tempa preset. Use a JSON preset exported from Tempa.")?;
        if preset.version != 1 {
            return Err("This preset version is not supported.");
        }
        // The default theme of older versions.
        if preset.theme_preset == "tempa-forge" {
            preset.theme_preset = theme::ThemePreset::TempaForge.id().to_owned();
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
        if !(11..=20).contains(&preset.font_size)
            || !(10..=18).contains(&preset.mono_font_size)
            || !(640..=1200).contains(&preset.chat_width)
        {
            return Err("The preset contains an unsupported font size or chat width.");
        }
        let keys = crate::keybindings::effective(&preset.keybindings, cx);
        // An export names the shortcuts that give up their key for its choices. Which
        // ones do depends on the defaults of the version that wrote it.
        let named = |defaults: &[(&str, &str)]| {
            defaults.iter().all(|(id, key)| {
                preset.keybindings.contains_key(*id)
                    || !preset
                        .keybindings
                        .values()
                        .any(|chord| chord.as_deref() == Some(key))
            })
        };
        let current: Vec<_> = crate::keybindings::SHORTCUTS
            .iter()
            .map(|item| (item.id, item.default))
            .collect();
        if !named(&current) && !named(&FIRST_KEYS) {
            return Err("The preset contains a reserved, invalid, or conflicting shortcut.");
        }
        for (id, chord) in &preset.keybindings {
            let Some(&effective) = keys.get(id.as_str()) else {
                return Err("The preset contains an unknown shortcut action.");
            };
            if effective != chord.as_deref() {
                return Err("The preset contains a reserved, invalid, or conflicting shortcut.");
            }
        }
        preset.keybindings.retain(|id, chord| {
            !crate::keybindings::SHORTCUTS
                .iter()
                .any(|action| action.id == id && chord.as_deref() == Some(action.default))
        });
        Ok(preset)
    }

    fn apply(&self, settings: &mut AppSettings) {
        settings.theme_preset.clone_from(&self.theme_preset);
        settings.dark_mode = self.dark_mode;
        // The preset names its mode, so the system's must not replace it.
        settings.follow_system_appearance = false;
        settings.font_size = self.font_size;
        settings.mono_font_size = self.mono_font_size;
        settings.always_reduce_motion = self.always_reduce_motion;
        settings.chat_width = self.chat_width;
        settings.default_diff_layout = self.default_diff_layout;
        settings.keybindings.retain(|id, _| {
            !crate::keybindings::SHORTCUTS
                .iter()
                .any(|action| action.id == id)
        });
        settings.keybindings.extend(self.keybindings.clone());
    }

    fn changes(&self, before: &Self, cx: &App) -> Vec<String> {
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
        summarize!(theme_preset, "Theme", |id: &String| {
            theme::ThemePreset::from_id(id).label()
        });
        summarize!(dark_mode, "Color mode", |mode: &bool| if *mode {
            "Dark"
        } else {
            "Light"
        });
        summarize!(font_size, "Interface font size", |v: &u16| *v);
        summarize!(mono_font_size, "Monospace font size", |v: &u16| *v);
        summarize!(chat_width, "Chat width", |v: &u16| *v);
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
        // What each action ends up with: a choice also takes its key from another action.
        let (old, new) = (
            crate::keybindings::effective(&before.keybindings, cx),
            crate::keybindings::effective(&self.keybindings, cx),
        );
        for action in crate::keybindings::SHORTCUTS {
            let show = |chord: Option<&str>| {
                chord.map_or_else(
                    || "Unassigned".to_owned(),
                    crate::keybindings::display_chord,
                )
            };
            let (old, new) = (show(old[action.id]), show(new[action.id]));
            if old != new {
                rows.push(format!("{}: {old} → {new}", action.label));
            }
        }
        rows
    }
}

struct Preview {
    target: PortablePreset,
    before: PortablePreset,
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
                    .placeholder("Paste Tempa preset JSON")
            }),
            preview: None,
        }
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
            let before = PortablePreset::from_settings(&latest, cx);
            let changes = target.changes(&before, cx);
            Ok::<_, &'static str>(Preview {
                target,
                before,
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
            if PortablePreset::from_settings(&latest, cx) != preview.before {
                return Err(
                    "Settings changed since the preview. Paste the preset again to review changes.",
                );
            }
            // Preserve every non-allowlisted field from current persistence. The preview
            // decoded the target; without today's defaults it would not pass again.
            let latest = self
                .engine
                .update_settings(|latest| preview.target.apply(latest))
                .map_err(|_| "Could not save the preset.")?;
            self.settings = latest.clone();
            self.saved_settings = latest;
            crate::motion_preference::choose(self.settings.always_reduce_motion, cx);
            let mode = if self.settings.dark_mode {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            theme::apply_preset(
                theme::ThemePreset::from_id(&self.settings.theme_preset),
                mode,
                Some(window),
                cx,
            );
            theme::apply_custom_colors(&self.settings.custom_theme_colors, cx);
            theme::apply_typography(self.settings.font_size, self.settings.mono_font_size, cx);
            cx.emit(SettingsEvent::KeybindingsChanged(
                self.settings.keybindings.clone(),
            ));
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
        let look = Look::new(cx);
        let preview = self.portable.preview.as_ref();
        let mut body = v_flex().p_4().gap_2()
            .child(div().text_sm().child("Move appearance and workspace shortcuts between Tempa installs. Does not include account, project, permission, or provider data. Custom color overrides stay local."))
            .child(h_flex().child(Button::new("copy-portable-preferences").outline().small().label("Copy preset JSON").on_click(cx.listener(|this, _, _, cx| {
                let result = this.engine.settings().ok().and_then(|latest| serde_json::to_string_pretty(&PortablePreset::from_settings(&latest, cx)).ok());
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
            let preset = PortablePreset::from_settings(&settings, app);
            let json = serde_json::to_string(&preset).unwrap();
            assert!(!json.contains("PRIVATE"));
            assert_eq!(PortablePreset::decode(&json, app).unwrap(), preset);
            let mut unknown = serde_json::to_value(&preset).unwrap();
            unknown["permission_rules"] = "PRIVATE_RULE".into();
            assert!(PortablePreset::decode(&unknown.to_string(), app).is_err());
            assert!(PortablePreset::decode(&"x".repeat(PRESET_MAX_BYTES + 1), app).is_err());
            for invalid in ["mod-q", "mod-b", "malformed"] {
                let mut invalid_preset = preset.clone();
                invalid_preset
                    .keybindings
                    .insert("chat.new".into(), Some(invalid.into()));
                assert!(
                    PortablePreset::decode(&serde_json::to_string(&invalid_preset).unwrap(), app)
                        .is_err()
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
            let mut future = preset.clone();
            future.version = 2;
            assert!(PortablePreset::decode(&serde_json::to_string(&future).unwrap(), app).is_err());
            let mut target = preset;
            target.chat_width = 920;
            let mut expect = settings.clone();
            expect.chat_width = 920;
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
        let engine = Engine::open(data.path()).unwrap();
        let before = AppSettings {
            permission_rules: "private value".into(),
            ..AppSettings::default()
        };
        engine.save_settings(&before).unwrap();
        cx.update(gpui_kit::init);
        let mut opened = None;
        let handle = cx.open_window(gpui_kit::size(px(950.), px(750.)), |window, app| {
            let view = app.new(|cx| {
                let mut view = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                view.open_group(Group::Portable, window, cx);
                view
            });
            opened = Some(view.clone());
            let input = view.read(app).portable.input.clone();
            let mut target = PortablePreset::from_settings(&before, app);
            target.always_reduce_motion = true;
            target.chat_width = 920;
            // The first version named the browser's shortcut to free `mod-shift-b`; it is
            // today's default, so the preview leaves it out.
            target.keybindings.extend([
                ("view.files".to_owned(), Some("mod-shift-b".to_owned())),
                ("view.browser".to_owned(), Some("mod-shift-j".to_owned())),
            ]);
            input.update(app, |input, cx| {
                input.set_value(serde_json::to_string(&target).unwrap(), window, cx)
            });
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
                PortablePreset::decode(&copy, app).unwrap().chat_width,
                before.chat_width
            );
            window.render_frame(app);
            window.click("preview-portable-preferences", app);
            let changes = &view.read(app).portable.preview.as_ref().unwrap().changes;
            // `mod-shift-b` is another action's today, which loses it.
            assert!(
                changes.iter().any(|row| row.ends_with("→ Unassigned")),
                "{changes:?}"
            );
            assert_eq!(engine.settings().unwrap(), before);
            assert!(!app.reduce_motion());
            window.render_frame(app);
            window.click("apply-portable-preferences", app);
            assert!(app.reduce_motion());
            let mut after = before.clone();
            after.chat_width = 920;
            after.always_reduce_motion = true;
            after
                .keybindings
                .insert("view.files".into(), Some("mod-shift-b".into()));
            assert_eq!(engine.settings().unwrap(), after);
        })
        .unwrap();
    }
}
