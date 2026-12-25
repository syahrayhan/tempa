//! Settings → Threads → Snooze options: the timed choices of every snooze menu.

use gpui_kit::base::Disableable as _;
use gpui_kit::{Entity, Subscription};
use tempa_core::now_ms;
use tempa_engine::{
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

/// The amount or time field of each row.
#[derive(Default)]
pub(super) struct SnoozeEditor {
    /// The list the fields were filled from.
    shown: Option<Vec<SnoozePresetSetting>>,
    fields: Vec<(Entity<InputState>, Subscription)>,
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
    /// Fills the fields again after the list changed.
    pub(super) fn sync_snooze_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.snooze.shown.as_ref() == Some(&self.settings.snooze_presets) {
            return;
        }
        // Rows sort when the editor opens, never while one is being changed.
        if self.snooze.shown.is_none() {
            let now = now_ms();
            sort_snooze_presets(&mut self.settings.snooze_presets, now);
            sort_snooze_presets(&mut self.saved_settings.snooze_presets, now);
        }
        let presets = self.settings.snooze_presets.clone();
        self.snooze.fields = presets
            .iter()
            .enumerate()
            .map(|(ix, preset)| {
                let field = new_input(window, cx, "", &field_text(preset));
                let changed = cx.subscribe_in(
                    &field,
                    window,
                    move |this, field, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                            let text = field.read(cx).value().to_string();
                            this.commit_snooze_field(ix, &text, cx);
                        }
                    },
                );
                (field, changed)
            })
            .collect();
        self.snooze.shown = Some(presets);
    }

    fn commit_snooze_field(&mut self, ix: usize, text: &str, cx: &mut Context<Self>) {
        let Some(preset) = self.settings.snooze_presets.get(ix) else {
            return;
        };
        match typed(preset, text) {
            Some(next) if next != *preset => self.replace_snooze_preset(ix, next, cx),
            // Unreadable or unchanged text gives way to the saved value.
            _ => {
                if field_text(preset) != text {
                    self.snooze.shown = None;
                    cx.notify();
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
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set(cx, |s| s.snooze_presets = default_snooze_presets());
                    })),
            )
        });
        let previews = preview_snooze_presets(&presets, now_ms());
        let rows: Vec<AnyElement> = presets
            .iter()
            .zip(previews)
            .zip(&self.snooze.fields)
            .enumerate()
            .map(|(ix, ((preset, preview), (field, _)))| {
                let text = match preview {
                    Ok(preset) => format!("{}  {}", preset.label, preset.when),
                    Err(why) => why.to_owned(),
                };
                self.snooze_row(ix, preset, text, field, look, cx)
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
                            .disabled(full)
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
            div()
                .w(px(80.))
                .child(Input::new(field).aria_label(label).small())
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
                        this.replace_snooze_preset(ix, duration(amount, unit), cx)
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
