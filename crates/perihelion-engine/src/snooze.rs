//! Snoozing: chats stay out of the main lists until a chosen time, or until
//! they ask for the user. Waking also restarts the quiet days that settle a chat.

use jiff::{Span, ZonedDateTime, civil::Weekday};
use perihelion_core::{ThreadId, ThreadStatus};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::Result;
use crate::settings::{AppSettings, SettleMark};

/// When a chat was snoozed, and until when; `None` lasts until woken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnoozeMark {
    pub at: i64,
    pub until: Option<i64>,
}

/// A snoozed chat's ID and the snooze it was found due under.
pub type DueSnooze = (String, Option<SnoozeMark>);

pub const MAX_SNOOZE_PRESETS: usize = 8;
pub const MAX_SNOOZE_PRESET_MINUTES: u32 = 30 * 24 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SnoozeDay {
    Today,
    Tomorrow,
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl SnoozeDay {
    pub const ALL: [Self; 9] = [
        Self::Today,
        Self::Tomorrow,
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
        Self::Saturday,
        Self::Sunday,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Tomorrow => "Tomorrow",
            Self::Monday => "Monday",
            Self::Tuesday => "Tuesday",
            Self::Wednesday => "Wednesday",
            Self::Thursday => "Thursday",
            Self::Friday => "Friday",
            Self::Saturday => "Saturday",
            Self::Sunday => "Sunday",
        }
    }

    fn weekday(self) -> Option<Weekday> {
        match self {
            Self::Today | Self::Tomorrow => None,
            Self::Monday => Some(Weekday::Monday),
            Self::Tuesday => Some(Weekday::Tuesday),
            Self::Wednesday => Some(Weekday::Wednesday),
            Self::Thursday => Some(Weekday::Thursday),
            Self::Friday => Some(Weekday::Friday),
            Self::Saturday => Some(Weekday::Saturday),
            Self::Sunday => Some(Weekday::Sunday),
        }
    }
}

/// One choice of the snooze menu as the user set it up, stored as T3 stores it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SnoozePresetSetting {
    /// A fixed time from now.
    After { minutes: u32 },
    /// A local time, `HH:MM`; a weekday is its next one after today.
    At { day: SnoozeDay, time: String },
}

impl SnoozePresetSetting {
    pub fn at(day: SnoozeDay, time: &str) -> Self {
        Self::At {
            day,
            time: time.into(),
        }
    }

    fn is_valid(&self) -> bool {
        match self {
            Self::After { minutes } => (1..=MAX_SNOOZE_PRESET_MINUTES).contains(minutes),
            Self::At { time, .. } => clock_time(time).is_some(),
        }
    }
}

/// The hour and minute of a `HH:MM` text.
pub fn clock_time(text: &str) -> Option<(i8, i8)> {
    let (hour, minute) = text.split_once(':')?;
    let number = |part: &str, below: i8| {
        (part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse::<i8>().ok())
            .flatten()
            .filter(|n| *n < below)
    };
    Some((number(hour, 24)?, number(minute, 60)?))
}

pub fn default_snooze_presets() -> Vec<SnoozePresetSetting> {
    use SnoozePresetSetting as P;
    vec![
        P::After { minutes: 60 },
        P::After { minutes: 180 },
        P::at(SnoozeDay::Today, "18:00"),
        P::at(SnoozeDay::Tomorrow, "09:00"),
        P::at(SnoozeDay::Monday, "09:00"),
    ]
}

/// Reads the saved list: a bad entry is dropped alone.
pub(crate) fn stored_snooze_presets<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<SnoozePresetSetting>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    let serde_json::Value::Array(entries) = value else {
        return Ok(default_snooze_presets());
    };
    Ok(entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<SnoozePresetSetting>(entry).ok())
        .filter(SnoozePresetSetting::is_valid)
        .take(MAX_SNOOZE_PRESETS)
        .collect())
}

/// What `Add option` puts in the list next: the first of these not in it.
pub fn next_snooze_preset(presets: &[SnoozePresetSetting]) -> SnoozePresetSetting {
    use SnoozePresetSetting as P;
    default_snooze_presets()
        .into_iter()
        .chain([
            P::After { minutes: 30 },
            P::at(SnoozeDay::Saturday, "09:00"),
            P::After { minutes: 24 * 60 },
        ])
        .find(|candidate| !presets.contains(candidate))
        .unwrap_or(P::After { minutes: 60 })
}

/// Whether the two offer the same choices; row order is only display order.
pub fn same_snooze_presets(left: &[SnoozePresetSetting], right: &[SnoozePresetSetting]) -> bool {
    let sorted = |list: &[SnoozePresetSetting]| {
        let mut ids: Vec<String> = list.iter().map(|preset| format!("{preset:?}")).collect();
        ids.sort();
        ids
    };
    sorted(left) == sorted(right)
}

/// Orders the editor's rows as the menu lists them, ones without a wake time
/// right now (a passed "Today") last.
pub fn sort_snooze_presets(presets: &mut [SnoozePresetSetting], now: i64) {
    if let Some(now) = local(now) {
        presets.sort_by_key(|preset| resolve(preset, &now).map_or(i64::MAX, |p| p.until));
    }
}

/// A timed choice of the snooze menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnoozePreset {
    pub label: String,
    /// The wake time on this machine's clock, such as `18:00` or `Mon 09:00`.
    pub when: String,
    pub until: i64,
}

/// The timed choices of `presets` at `now` (Unix ms), soonest first.
pub fn snooze_presets(presets: &[SnoozePresetSetting], now: i64) -> Vec<SnoozePreset> {
    local(now)
        .map(|now| presets_at(presets, &now))
        .unwrap_or_default()
}

/// What each row of the editor comes to at `now`: its menu entry, or why the
/// menu leaves it out.
pub fn preview_snooze_presets(
    presets: &[SnoozePresetSetting],
    now: i64,
) -> Vec<std::result::Result<SnoozePreset, &'static str>> {
    let Some(now) = local(now) else {
        return Vec::new();
    };
    let mut wakes = Vec::new();
    presets
        .iter()
        .enumerate()
        .map(|(ix, setting)| {
            let preset = resolve(setting, &now).ok_or("Passed for today")?;
            if presets[..ix].contains(setting) {
                return Err("Duplicate of an option above");
            }
            if wakes.contains(&(preset.until / 60_000)) {
                return Err("Same time as an option above");
            }
            wakes.push(preset.until / 60_000);
            Ok(preset)
        })
        .collect()
}

/// How `until` reads beside a snoozed chat at `now`.
pub fn wake_label(now: i64, until: i64) -> String {
    match (local(now), local(until)) {
        (Some(now), Some(until)) => when_label(&now, &until),
        _ => String::new(),
    }
}

/// Reads a custom wake time typed by the user: a duration (`45m`, `3h`,
/// `2d`), a time today or else tomorrow (`17:30`), or `2026-12-31 09:00`.
/// `None` when it is none of those or not after `now`.
pub fn parse_snooze_until(text: &str, now: i64) -> Option<i64> {
    parse_at(text.trim(), &local(now)?)
}

fn local(ms: i64) -> Option<ZonedDateTime> {
    let time = jiff::Timestamp::from_millisecond(ms).ok()?;
    Some(time.to_zoned_datetime(jiff::tz::TimeZone::system()))
}

fn millis(time: &ZonedDateTime) -> i64 {
    time.timestamp().as_millisecond()
}

/// `hour:minute` on the day `days` after `now`.
fn clock(now: &ZonedDateTime, days: i64, hour: i8, minute: i8) -> Option<ZonedDateTime> {
    now.date()
        .checked_add(Span::new().try_days(days).ok()?)
        .ok()?
        .at(hour, minute, 0, 0)
        .to_zoned_datetime(now.time_zone().clone())
        .ok()
}

/// How a wake time reads in the menu: the time alone for today, else with its
/// weekday, or its date once a week is not enough to tell.
fn when_label(now: &ZonedDateTime, wake: &ZonedDateTime) -> String {
    let week_out = clock(now, 7, 0, 0);
    let time = time_of(wake);
    if wake.date() == now.date() {
        return time;
    }
    let day = if week_out.is_some_and(|week| *wake < week) {
        "%a"
    } else {
        "%b %-d"
    };
    format!("{} {time}", wake.strftime(day))
}

fn time_of(wake: &ZonedDateTime) -> String {
    crate::clock::time_of_day(wake.hour().into(), wake.minute().into())
}

/// How a duration reads in the menu, in its largest whole unit.
fn duration_label(minutes: u32) -> String {
    let (amount, unit) = if minutes.is_multiple_of(24 * 60) {
        (minutes / (24 * 60), "day")
    } else if minutes.is_multiple_of(60) {
        (minutes / 60, "hour")
    } else {
        (minutes, "minute")
    };
    let plural = if amount == 1 { "" } else { "s" };
    format!("In {amount} {unit}{plural}")
}

/// `None` for a "Today" whose time has passed.
fn resolve(setting: &SnoozePresetSetting, now: &ZonedDateTime) -> Option<SnoozePreset> {
    let (wake, label, names_day) = match setting {
        SnoozePresetSetting::After { minutes } => {
            let span = Span::new().try_minutes(i64::from(*minutes)).ok()?;
            let wake = now.checked_add(span).ok()?;
            (wake, duration_label(*minutes), false)
        }
        SnoozePresetSetting::At { day, time } => {
            let (hour, minute) = clock_time(time)?;
            let days = match day.weekday() {
                Some(weekday) => match i64::from(now.weekday().until(weekday)) {
                    0 => 7,
                    days => days,
                },
                None => i64::from(*day == SnoozeDay::Tomorrow),
            };
            let mut wake = clock(now, days, hour, minute)?;
            // A time the clock shows twice: the second one if the first passed.
            if wake <= *now {
                let zone = now.time_zone().clone();
                wake = zone
                    .to_ambiguous_zoned_datetime(wake.datetime())
                    .later()
                    .ok()?;
            }
            if wake <= *now {
                return None;
            }
            let label = match (days, day) {
                (0, _) if hour < 12 => "This morning".to_owned(),
                (0, _) if hour < 17 => "This afternoon".to_owned(),
                (0, _) => "This evening".to_owned(),
                (1, _) => "Tomorrow".to_owned(),
                (_, SnoozeDay::Monday) => "Next week".to_owned(),
                (7, day) => format!("Next {}", day.label()),
                (_, day) => day.label().to_owned(),
            };
            // "Next week" does not say which day it wakes.
            (wake, label, !(days > 1 && *day == SnoozeDay::Monday))
        }
    };
    let when = if names_day {
        time_of(&wake)
    } else {
        when_label(now, &wake)
    };
    Some(SnoozePreset {
        label,
        when,
        until: millis(&wake),
    })
}

fn presets_at(presets: &[SnoozePresetSetting], now: &ZonedDateTime) -> Vec<SnoozePreset> {
    let mut out: Vec<SnoozePreset> = presets
        .iter()
        .filter_map(|setting| resolve(setting, now))
        .collect();
    // Soonest first, one row per wake minute; a stable sort keeps the saved
    // order of a tie.
    out.sort_by_key(|preset| preset.until / 60_000);
    out.dedup_by_key(|preset| preset.until / 60_000);
    out
}

fn parse_at(text: &str, now: &ZonedDateTime) -> Option<i64> {
    let wake = if let Some(unit) = text.chars().last().filter(char::is_ascii_alphabetic) {
        let amount: i64 = text[..text.len() - 1].trim().parse().ok()?;
        let span = match unit.to_ascii_lowercase() {
            'm' => Span::new().try_minutes(amount),
            'h' => Span::new().try_hours(amount),
            'd' => Span::new().try_days(amount),
            _ => return None,
        };
        now.checked_add(span.ok()?).ok()?
    } else if let Some((date, time)) = text.split_once(' ') {
        let date: jiff::civil::Date = date.parse().ok()?;
        let time: jiff::civil::Time = time.trim().parse().ok()?;
        date.to_datetime(time)
            .to_zoned_datetime(now.time_zone().clone())
            .ok()?
    } else {
        let time: jiff::civil::Time = text.parse().ok()?;
        let today = clock(now, 0, time.hour(), time.minute())?;
        if today > *now {
            today
        } else {
            clock(now, 1, time.hour(), time.minute())?
        }
    };
    (wake > *now).then(|| millis(&wake))
}

/// Whether a chat snoozed as `mark` comes back now. Only its time, a request
/// for the user, a fresh failure or a new message wake it; a turn that was
/// already running may finish out of sight.
fn wakes(
    status: ThreadStatus,
    updated_at: i64,
    last_run_at: Option<i64>,
    mark: Option<SnoozeMark>,
    now: i64,
) -> bool {
    if status == ThreadStatus::NeedsApproval {
        return true;
    }
    // Snoozed before wake times existed: it stays until woken or asking.
    let Some(mark) = mark else { return false };
    mark.until.is_some_and(|until| until <= now)
        || (status == ThreadStatus::Failed && updated_at > mark.at)
        || last_run_at.is_some_and(|at| at > mark.at)
}

fn wake(settings: &mut AppSettings, id: &str, now: i64) {
    settings.snoozed_threads.retain(|snoozed| snoozed != id);
    settings.snooze_marks.remove(id);
    let back = SettleMark {
        settled: false,
        at: now,
    };
    settings.settle_marks.insert(id.to_owned(), back);
}

impl Engine {
    /// Snoozes `thread_id` until `until` (Unix ms), or until woken.
    pub fn snooze_thread(&self, thread_id: &str, until: Option<i64>) -> Result<AppSettings> {
        self.snooze_threads(&[thread_id], until)
    }

    /// [`Engine::snooze_thread`] for each chat, in one write.
    pub fn snooze_threads(&self, thread_ids: &[&str], until: Option<i64>) -> Result<AppSettings> {
        let mark = SnoozeMark {
            at: perihelion_core::now_ms(),
            until,
        };
        self.update_settings(|s| {
            for thread_id in thread_ids {
                if !s.snoozed_threads.iter().any(|id| id == thread_id) {
                    s.snoozed_threads.push((*thread_id).to_owned());
                }
                s.snooze_marks.insert((*thread_id).to_owned(), mark);
            }
        })
    }

    /// Brings a snoozed chat back to the active list.
    pub fn wake_thread(&self, thread_id: &str) -> Result<AppSettings> {
        let now = perihelion_core::now_ms();
        self.update_settings(|s| wake(s, thread_id, now))
    }

    /// The snoozed chats that are due, each with the snooze it was due under.
    /// Only reads, so it can run off the UI thread;
    /// [`Engine::wake_snoozed`] does the write.
    pub fn due_snoozes(&self, now: i64) -> Result<Vec<DueSnooze>> {
        let settings = self.settings()?;
        let mut due = Vec::new();
        for id in &settings.snoozed_threads {
            let thread_id = ThreadId::from(id.clone());
            let mark = settings.snooze_marks.get(id).copied();
            // A deleted chat is dropped from the list too.
            let Some(thread) = self.inner.store.get_thread(&thread_id)? else {
                due.push((id.clone(), mark));
                continue;
            };
            let last_run_at = self
                .inner
                .store
                .latest_run(&thread_id)?
                .map(|run| run.started_at);
            if wakes(thread.status, thread.updated_at, last_run_at, mark, now) {
                due.push((id.clone(), mark));
            }
        }
        Ok(due)
    }

    /// Wakes `due`, leaving chats woken or snoozed again in the meantime;
    /// `None` when that leaves none. Settings are written as one JSON value, so
    /// call this where the other settings changes are made.
    pub fn wake_snoozed(&self, due: &[DueSnooze], now: i64) -> Result<Option<AppSettings>> {
        let settings = self.settings()?;
        let still: Vec<&str> = due
            .iter()
            .filter(|(id, mark)| {
                settings.snoozed_threads.contains(id)
                    && settings.snooze_marks.get(id).copied() == *mark
            })
            .map(|(id, _)| id.as_str())
            .collect();
        if still.is_empty() {
            return Ok(None);
        }
        self.update_settings(|s| {
            for id in still {
                wake(s, id, now);
            }
        })
        .map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> ZonedDateTime {
        let time: jiff::civil::DateTime = text.parse().unwrap();
        time.to_zoned_datetime(jiff::tz::TimeZone::UTC).unwrap()
    }

    #[test]
    fn presets_follow_the_clock() {
        // A Thursday morning.
        let defaults = default_snooze_presets();
        let presets = presets_at(&defaults, &at("2026-12-24T09:30"));
        let shown: Vec<_> = presets
            .iter()
            .map(|p| (p.label.as_str(), p.when.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("In 1 hour", "10:30"),
                ("In 3 hours", "12:30"),
                ("This evening", "18:00"),
                ("Tomorrow", "09:00"),
                ("Next week", "Mon 09:00"),
            ]
        );
        // The evening has passed, and on a Sunday next week is tomorrow.
        let late = presets_at(&defaults, &at("2026-12-27T20:00"));
        let shown: Vec<_> = late.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(shown, ["In 1 hour", "In 3 hours", "Tomorrow"]);
        // On a Monday next week is a whole week out.
        let monday = presets_at(&defaults, &at("2026-12-28T10:00"));
        assert_eq!(monday.last().unwrap().when, "Jan 4 09:00");
    }

    #[test]
    fn chosen_presets_are_named_as_in_t3_and_bad_saved_ones_are_dropped() {
        // A Thursday at noon.
        let now = at("2026-12-24T12:00");
        let shown = |setting: SnoozePresetSetting| {
            resolve(&setting, &now).map(|p| format!("{} {}", p.label, p.when))
        };
        let after = |minutes| shown(SnoozePresetSetting::After { minutes });
        assert_eq!(after(45).unwrap(), "In 45 minutes 12:45");
        assert_eq!(after(48 * 60).unwrap(), "In 2 days Sat 12:00");
        let clock = |day, time| shown(SnoozePresetSetting::at(day, time));
        assert_eq!(clock(SnoozeDay::Today, "11:00"), None);
        assert_eq!(
            clock(SnoozeDay::Today, "15:00").unwrap(),
            "This afternoon 15:00"
        );
        assert_eq!(
            clock(SnoozeDay::Saturday, "09:00").unwrap(),
            "Saturday 09:00"
        );
        assert_eq!(
            clock(SnoozeDay::Thursday, "09:00").unwrap(),
            "Next Thursday 09:00"
        );

        #[derive(serde::Deserialize)]
        struct Saved(#[serde(deserialize_with = "stored_snooze_presets")] Vec<SnoozePresetSetting>);
        let raw = r#"[{"kind":"after","minutes":0},{"kind":"at","day":"today","time":"9:00"},
            {"kind":"later"},7,{"kind":"at","day":"friday","time":"09:30"}]"#;
        let saved: Saved = serde_json::from_str(raw).unwrap();
        assert_eq!(
            saved.0,
            [SnoozePresetSetting::at(SnoozeDay::Friday, "09:30")]
        );
        let odd: Saved = serde_json::from_str("\"nonsense\"").unwrap();
        assert_eq!(odd.0, default_snooze_presets());
        let none: Saved = serde_json::from_str("[]").unwrap();
        assert!(none.0.is_empty(), "removing every option is a choice");

        let mut rows = default_snooze_presets();
        let added = next_snooze_preset(&rows);
        assert_eq!(added, SnoozePresetSetting::After { minutes: 30 });
        rows.push(rows[0].clone());
        let preview = preview_snooze_presets(&rows, millis(&now));
        assert_eq!(
            preview.last().unwrap().as_ref().unwrap_err(),
            &"Duplicate of an option above"
        );
    }

    #[test]
    fn custom_times_are_durations_times_or_dates() {
        let now = at("2026-12-24T09:30");
        let parsed = |text| parse_at(text, &now);
        let ms = |text| Some(millis(&at(text)));
        assert_eq!(parsed("45m"), ms("2026-12-24T10:15"));
        assert_eq!(parsed("3 h"), ms("2026-12-24T12:30"));
        assert_eq!(parsed("2d"), ms("2026-12-26T09:30"));
        assert_eq!(parsed("17:30"), ms("2026-12-24T17:30"));
        assert_eq!(parsed("08:00"), ms("2026-12-25T08:00"));
        assert_eq!(parsed("2026-12-31 09:00"), ms("2026-12-31T09:00"));
        for bad in ["", "soon", "0m", "-1h", "5y", "2020-01-01 09:00", "é"] {
            assert_eq!(parsed(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_snooze_ends_at_its_time_or_when_the_chat_asks() {
        use ThreadStatus::{Failed, Idle, NeedsApproval, Running};
        let mark = Some(SnoozeMark {
            at: 100,
            until: Some(500),
        });
        assert!(!wakes(Idle, 90, Some(90), mark, 499));
        assert!(wakes(Idle, 90, None, mark, 500));
        assert!(wakes(NeedsApproval, 90, None, mark, 101));
        assert!(wakes(Failed, 101, None, mark, 101));
        assert!(!wakes(Failed, 100, None, mark, 101), "an old failure");
        assert!(wakes(Running, 101, Some(101), mark, 101), "a new message");
        assert!(!wakes(Running, 300, Some(90), mark, 300), "still working");
        let forever = Some(SnoozeMark {
            at: 100,
            until: None,
        });
        assert!(!wakes(Idle, 90, Some(90), forever, i64::MAX));
        assert!(!wakes(Idle, 90, Some(90), None, i64::MAX));
    }

    #[test]
    fn due_chats_wake_and_deleted_ones_are_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Later", crate::Isolation::ProjectRoot)
            .unwrap();
        let id = thread.id.as_str();
        let wake_at = |now| {
            let due = engine.due_snoozes(now).unwrap();
            engine.wake_snoozed(&due, now).unwrap()
        };
        engine.snooze_thread(id, Some(i64::MAX)).unwrap();
        assert_eq!(wake_at(perihelion_core::now_ms()), None);
        engine.snooze_thread(id, Some(1)).unwrap();
        // Snoozed again after it was found due: the newer snooze holds.
        let due = engine.due_snoozes(perihelion_core::now_ms()).unwrap();
        engine.snooze_thread(id, None).unwrap();
        assert_eq!(engine.wake_snoozed(&due, 2).unwrap(), None);
        engine.snooze_thread(id, Some(1)).unwrap();
        let woken = wake_at(perihelion_core::now_ms()).unwrap();
        assert!(woken.snoozed_threads.is_empty() && woken.snooze_marks.is_empty());
        assert!(!woken.settle_marks[id].settled);
        engine.snooze_thread("gone", None).unwrap();
        assert!(wake_at(0).unwrap().snoozed_threads.is_empty());
    }
}
