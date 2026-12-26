//! Settings → Threads → Snooze options: the timed choices of every snooze menu.

use gpui_kit::base::Disableable as _;
use gpui_kit::{Entity, Subscription};
use perihelion_core::now_ms;
use perihelion_engine::{
    MAX_SNOOZE_PRESET_MINUTES, MAX_SNOOZE_PRESETS, SnoozeDay, SnoozePresetSetting, clock_time,
    default_snooze_presets, next_snooze_preset, preview_snooze_presets, same_snooze_presets,
    snooze_presets, sort_snooze_presets,
};

use super::*;

const DESCRIPTION: &str =
    "Choices in every snooze menu, listed soonest first. Weekdays mean the next one after today.";

/// Each row's controls need an id of their own.
const WHEN_IDS: [&str; MAX_SNOOZE_PRESETS] = [
    "snooze-when-0",
    "snooze-when-1",
    "snooze-when-2",
    "snooze-when-3",
    "snooze-when-4",
    "snooze-when-5",
    "snooze-when-6",
    "snooze-when-7",
];
const UNIT_IDS: [&str; MAX_SNOOZE_PRESETS] = [
    "snooze-unit-0",
    "snooze-unit-1",
    "snooze-unit-2",
    "snooze-unit-3",
    "snooze-unit-4",
    "snooze-unit-5",
    "snooze-unit-6",
    "snooze-unit-7",
];

/// The amount or time field of each row; `None` until first drawn.
#[derive(Default)]
pub(super) struct SnoozeEditor {
    rows: Option<Vec<SnoozeRow>>,
}

struct SnoozeRow {
    /// The preset the field was filled from.
    preset: SnoozePresetSetting,
    field: Entity<InputState>,
    _changed: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Unit {
    Minutes,
    Hours,
    Days,
}

impl Unit {
    fn minutes(self) -> u32 {
        match self {
            Self::Minutes => 1,
            Self::Hours => 60,
            Self::Days => 24 * 60,
        }
    }

    /// The largest unit that says `minutes` in whole numbers.
    fn of(minutes: u32) -> Self {
        if minutes.is_multiple_of(Self::Days.minutes()) {
            Self::Days
        } else if minutes.is_multiple_of(Self::Hours.minutes()) {
            Self::Hours
        } else {
            Self::Minutes
        }
    }
}

/// `amount` of `unit`, kept within the limits.
fn duration(amount: u32, unit: Unit) -> SnoozePresetSetting {
    let minutes = amount.saturating_mul(unit.minutes());
    SnoozePresetSetting::After {
        minutes: minutes.clamp(1, MAX_SNOOZE_PRESET_MINUTES),
    }
}

/// What the field of `preset` holds.
fn field_text(preset: &SnoozePresetSetting) -> String {
    match preset {
        SnoozePresetSetting::After { minutes } => {
            (minutes / Unit::of(*minutes).minutes()).to_string()
        }
        SnoozePresetSetting::At { time, .. } => time.clone(),
    }
}

/// The preset `preset` becomes when its field reads `text`; `None` when the
/// text is no amount or time.
fn typed(preset: &SnoozePresetSetting, text: &str) -> Option<SnoozePresetSetting> {
    let text = text.trim();
    match preset {
        SnoozePresetSetting::After { minutes } => {
            let amount: u32 = text.parse().ok().filter(|n| *n > 0)?;
            Some(duration(amount, Unit::of(*minutes)))
        }
        SnoozePresetSetting::At { day, .. } => {
            let (hour, minute) = clock_time(&format!("{text:0>5}"))?;
            Some(SnoozePresetSetting::at(
                *day,
                &format!("{hour:02}:{minute:02}"),
            ))
        }
    }
}

impl SettingsView {
    /// Brings the fields up to the list. A row keeps its field, as one being
    /// typed in must keep its focus and text.
    pub(super) fn sync_snooze_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let drawn = self.snooze.rows.as_ref();
        if drawn.is_some_and(|rows| {
            rows.iter()
                .map(|row| &row.preset)
                .eq(&self.settings.snooze_presets)
        }) {
            return;
        }
        // Rows sort when the editor opens, never while one is being changed.
        if drawn.is_none() {
            let now = now_ms();
            sort_snooze_presets(&mut self.settings.snooze_presets, now);
            sort_snooze_presets(&mut self.saved_settings.snooze_presets, now);
        }
        let presets = self.settings.snooze_presets.clone();
        let mut old: Vec<Option<SnoozeRow>> = self
            .snooze
            .rows
            .take()
            .unwrap_or_default()
            .into_iter()
            .map(Some)
            .collect();
        // Unchanged rows first, where they are and then where a removal moved them.
        let mut kept: Vec<Option<SnoozeRow>> = presets
            .iter()
            .enumerate()
            .map(|(ix, preset)| old.get_mut(ix)?.take_if(|row| row.preset == *preset))
            .collect();
        for (slot, preset) in kept.iter_mut().zip(&presets) {
            if slot.is_none() {
                *slot = old
                    .iter_mut()
                    .find_map(|row| row.take_if(|row| row.preset == *preset));
            }
        }
        let rows = kept
            .into_iter()
            .zip(presets)
            .enumerate()
            .map(|(ix, (kept, preset))| {
                let Some(mut row) = kept.or_else(|| old.get_mut(ix)?.take()) else {
                    return self.new_snooze_row(preset, window, cx);
                };
                if row.preset != preset {
                    row.field.update(cx, |field, cx| {
                        field.set_value(field_text(&preset), window, cx)
                    });
                    row.preset = preset;
                }
                row
            })
            .collect();
        self.snooze.rows = Some(rows);
    }

    fn new_snooze_row(
        &mut self,
        preset: SnoozePresetSetting,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SnoozeRow {
        let field = new_input(window, cx, "", &field_text(&preset));
        let changed = cx.subscribe_in(
            &field,
            window,
            |this, field, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.commit_snooze_field(field, window, cx);
                }
            },
        );
        SnoozeRow {
            preset,
            field,
            _changed: changed,
        }
    }

    fn commit_snooze_field(
        &mut self,
        field: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut rows = self.snooze.rows.iter().flatten().enumerate();
        let Some((ix, row)) = rows.find(|(_, row)| row.field == *field) else {
            return;
        };
        let preset = row.preset.clone();
        // The list changed and the rows are not drawn yet.
        if self.settings.snooze_presets.get(ix) != Some(&preset) {
            return;
        }
        let text = field.read(cx).value().to_string();
        match typed(&preset, &text) {
            Some(next) if next != preset => self.replace_snooze_preset(ix, next, cx),
            // Unreadable or unchanged text gives way to the saved value.
            _ => {
                if field_text(&preset) != text {
                    field.update(cx, |field, cx| {
                        field.set_value(field_text(&preset), window, cx)
                    });
                }
            }
        }
    }

    fn replace_snooze_preset(
        &mut self,
        ix: usize,
        next: SnoozePresetSetting,
        cx: &mut Context<Self>,
    ) {
        self.set(cx, |settings| {
            if let Some(preset) = settings.snooze_presets.get_mut(ix) {
                *preset = next;
            }
        });
    }

    pub(super) fn snooze_section(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let presets = self.settings.snooze_presets.clone();
        let changed = !same_snooze_presets(&presets, &default_snooze_presets());
        let reset = div().when(changed, |this| {
            this.child(
                Button::new("reset-snooze-options")
                    .ghost()
                    .small()
                    .label("Reset")
                    .accessibility_label("Reset snooze options to default")
                    .disabled(self.locked_by(&["snooze_presets"]).is_some())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set(cx, |s| s.snooze_presets = default_snooze_presets());
                    })),
            )
        });
        let previews = preview_snooze_presets(&presets, now_ms());
        let rows: Vec<AnyElement> = presets
            .iter()
            .zip(previews)
            .zip(self.snooze.rows.iter().flatten())
            .enumerate()
            .map(|(ix, ((preset, preview), row))| {
                let text = match preview {
                    Ok(preset) => format!("{}  {}", preset.label, preset.when),
                    Err(why) => why.to_owned(),
                };
                self.snooze_row(ix, preset, text, &row.field, look, cx)
            })
            .collect();
        let menu = snooze_presets(&presets, now_ms());
        let repeated = |label: &str| menu.iter().filter(|p| p.label == label).count() > 1;
        let now_offers = if menu.is_empty() {
            "Menus offer only Custom…".to_owned()
        } else {
            let names: Vec<String> = menu
                .iter()
                .map(|p| {
                    if repeated(&p.label) {
                        format!("{} {}", p.label, p.when)
                    } else {
                        p.label.clone()
                    }
                })
                .collect();
            format!("Menu now: {}", names.join(" · "))
        };
        let full = presets.len() >= MAX_SNOOZE_PRESETS;
        let locked = self.locked_by(&["snooze_presets"]);
        let fixed = locked.is_some();
        let list = v_flex()
            .px_4()
            .py_3()
            .gap_2()
            .children(rows)
            .child(div().text_xs().text_color(look.muted).child(now_offers))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("add-snooze-option")
                            .ghost()
                            .small()
                            .icon(IconName::Plus)
                            .label("Add option")
                            .disabled(full || fixed)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set(cx, |s| {
                                    let next = next_snooze_preset(&s.snooze_presets);
                                    s.snooze_presets.push(next);
                                });
                            })),
                    )
                    .when(full, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(look.muted)
                                .child(format!("Up to {MAX_SNOOZE_PRESETS} options")),
                        )
                    }),
            )
            .into_any_element();
        vec![
            setting_row(look, "Snooze options", Some(DESCRIPTION.into()), reset),
            list,
        ]
    }

    fn snooze_row(
        &self,
        ix: usize,
        preset: &SnoozePresetSetting,
        preview: String,
        field: &Entity<InputState>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let day = match preset {
            SnoozePresetSetting::After { .. } => None,
            SnoozePresetSetting::At { day, .. } => Some(*day),
        };
        let whens = std::iter::once(("In".into(), None))
            .chain(
                SnoozeDay::ALL
                    .into_iter()
                    .map(|day| (day.label().into(), Some(day))),
            )
            .collect();
        let when = self.pick(
            WHEN_IDS[ix],
            "When",
            whens,
            day,
            move |this, day: Option<SnoozeDay>, _, cx| {
                let next = match (this.settings.snooze_presets.get(ix), day) {
                    (Some(SnoozePresetSetting::At { time, .. }), Some(day)) => {
                        SnoozePresetSetting::at(day, time)
                    }
                    (Some(_), Some(day)) => SnoozePresetSetting::at(day, "09:00"),
                    (Some(SnoozePresetSetting::At { .. }), None) => duration(1, Unit::Hours),
                    _ => return,
                };
                this.replace_snooze_preset(ix, next, cx);
            },
            cx,
        );
        let input = |label: &'static str| {
            div().w(px(80.)).child(
                Input::new(field)
                    .aria_label(label)
                    .small()
                    .disabled(self.locked_by(&["snooze_presets"]).is_some()),
            )
        };
        let value = match preset {
            SnoozePresetSetting::After { minutes } => {
                let amount = minutes / Unit::of(*minutes).minutes();
                let units = [
                    ("minute", Unit::Minutes),
                    ("hour", Unit::Hours),
                    ("day", Unit::Days),
                ]
                .map(|(name, unit)| {
                    let plural = if amount == 1 { "" } else { "s" };
                    (format!("{name}{plural}").into(), unit)
                });
                let unit = self.pick(
                    UNIT_IDS[ix],
                    "Unit",
                    units.to_vec(),
                    Unit::of(*minutes),
                    move |this, unit, _, cx| {
                        // Read now: opening the menu saves an amount just typed.
                        if let Some(SnoozePresetSetting::After { minutes }) =
                            this.settings.snooze_presets.get(ix)
                        {
                            let amount = minutes / Unit::of(*minutes).minutes();
                            this.replace_snooze_preset(ix, duration(amount, unit), cx)
                        }
                    },
                    cx,
                );
                h_flex().gap_2().child(input("Amount")).child(unit)
            }
            SnoozePresetSetting::At { .. } => h_flex()
                .gap_2()
                .items_center()
                .child(div().text_xs().text_color(look.muted).child("at"))
                .child(input("Time")),
        };
        let number = ix + 1;
        h_flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(when)
            .child(value)
            .child(div().flex_1())
            .child(div().text_xs().text_color(look.muted).child(preview))
            .child(
                Button::new(("remove-snooze-option", ix))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .accessibility_label(format!("Remove snooze option {number}"))
                    .disabled(self.locked_by(&["snooze_presets"]).is_some())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set(cx, |s| {
                            if ix < s.snooze_presets.len() {
                                s.snooze_presets.remove(ix);
                            }
                        });
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_view::choose_menu_item;
    use gpui_kit::component::Root;
    use gpui_kit::{
        AppContext as _, Focusable as _, TestAppContext, size, test::TestWindowExt as _,
    };

    #[gpui_kit::test]
    fn committing_one_row_keeps_the_field_typed_in_next(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        // No time of day: where such a row is sorted depends on the clock.
        let mut settings = engine.settings().unwrap();
        settings
            .snooze_presets
            .retain(|preset| matches!(preset, SnoozePresetSetting::After { .. }));
        engine.save_settings(&settings).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let window = cx.open_window(size(px(1000.), px(1400.)), |window, app| {
            let entity = app.new(|cx| {
                let mut this = SettingsView::new_unprobed(engine.clone(), None, window, cx);
                this.tab = SettingsTab::Threads;
                this
            });
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let (view, window): (_, gpui_kit::AnyWindowHandle) = (view.unwrap(), window.into());
        // Focus and blur are only reported in the active window.
        cx.update_window(window, |_, window, _| window.activate_window())
            .unwrap();
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let field = |ix: usize, app: &App| {
            view.read(app).snooze.rows.as_ref().unwrap()[ix]
                .field
                .clone()
        };
        let replace = |ix: usize, text: &str, window: &mut Window, app: &mut App| {
            field(ix, app).update(app, |field, cx| field.focus(window, cx));
            window.render_frame(app);
            window.press("cmd-a", app);
            window.input(text, app);
        };
        step(&|window, app| replace(0, "2", window, app));
        // Leaving row 1 saves it while row 2 is being typed in.
        step(&|window, app| replace(1, "7", window, app));
        step(&|window, app| {
            assert_eq!(
                view.read(app).settings.snooze_presets[0],
                SnoozePresetSetting::After { minutes: 120 }
            );
            let second = field(1, app);
            assert_eq!(second.read(app).value().as_ref(), "7");
            assert!(second.focus_handle(app).is_focused(window));
        });
        // A typed amount goes with the unit picked next.
        step(&|window, app| replace(0, "3", window, app));
        step(&|window, app| window.click(UNIT_IDS[0], app));
        step(&|window, app| choose_menu_item(window, "days", app));
        step(&|_, app| {
            assert_eq!(
                view.read(app).settings.snooze_presets[0],
                SnoozePresetSetting::After { minutes: 3 * 1440 }
            );
        });
    }

    #[test]
    fn typed_amounts_and_times_are_kept_within_the_limits() {
        let after = |minutes| SnoozePresetSetting::After { minutes };
        assert_eq!(field_text(&after(120)), "2");
        assert_eq!(typed(&after(120), " 5 "), Some(after(300)));
        assert_eq!(
            typed(&after(24 * 60), "99999999"),
            Some(after(MAX_SNOOZE_PRESET_MINUTES))
        );
        assert_eq!(typed(&after(45), "0"), None);
        let at = SnoozePresetSetting::at(SnoozeDay::Friday, "09:00");
        assert_eq!(
            typed(&at, "7:30"),
            Some(SnoozePresetSetting::at(SnoozeDay::Friday, "07:30"))
        );
        assert_eq!(typed(&at, "25:00"), None);
        assert_eq!(typed(&at, "nine"), None);
    }
}
