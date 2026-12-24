//! Snoozing: chats stay out of the main lists until a chosen time, or until
//! they ask for the user. Waking also restarts the quiet days that settle a chat.

use jiff::{Span, ZonedDateTime, civil::Weekday};
use serde::{Deserialize, Serialize};
use tempa_core::{ThreadId, ThreadStatus};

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

/// A timed choice of the snooze menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnoozePreset {
    pub label: &'static str,
    /// The wake time on this machine's clock, such as `18:00` or `Mon 09:00`.
    pub when: String,
    pub until: i64,
}

/// The timed choices at `now` (Unix ms), soonest first.
pub fn snooze_presets(now: i64) -> Vec<SnoozePreset> {
    local(now).map(|now| presets_at(&now)).unwrap_or_default()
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
    let format = if wake.date() == now.date() {
        "%H:%M"
    } else if week_out.is_some_and(|week| *wake < week) {
        "%a %H:%M"
    } else {
        "%b %-d %H:%M"
    };
    wake.strftime(format).to_string()
}

fn presets_at(now: &ZonedDateTime) -> Vec<SnoozePreset> {
    let after = |hours: i64| now.checked_add(Span::new().try_hours(hours).ok()?).ok();
    let to_monday = i64::from(now.weekday().until(Weekday::Monday));
    let to_monday = if to_monday == 0 { 7 } else { to_monday };
    let mut out: Vec<SnoozePreset> = [
        ("In 1 hour", after(1)),
        ("In 3 hours", after(3)),
        ("This evening", clock(now, 0, 18, 0)),
        ("Tomorrow", clock(now, 1, 9, 0)),
        ("Next week", clock(now, to_monday, 9, 0)),
    ]
    .into_iter()
    .filter_map(|(label, wake)| {
        let wake = wake.filter(|wake| wake > now)?;
        Some(SnoozePreset {
            label,
            when: when_label(now, &wake),
            until: millis(&wake),
        })
    })
    .collect();
    // Soonest first, one row per wake minute.
    out.sort_by_key(|preset| preset.until);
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
        let mark = SnoozeMark {
            at: tempa_core::now_ms(),
            until,
        };
        self.update_settings(|s| {
            if !s.snoozed_threads.iter().any(|id| id == thread_id) {
                s.snoozed_threads.push(thread_id.to_owned());
            }
            s.snooze_marks.insert(thread_id.to_owned(), mark);
        })
    }

    /// Brings a snoozed chat back to the active list.
    pub fn wake_thread(&self, thread_id: &str) -> Result<AppSettings> {
        let now = tempa_core::now_ms();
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
        let presets = presets_at(&at("2026-12-24T09:30"));
        let shown: Vec<_> = presets.iter().map(|p| (p.label, p.when.as_str())).collect();
        assert_eq!(
            shown,
            [
                ("In 1 hour", "10:30"),
                ("In 3 hours", "12:30"),
                ("This evening", "18:00"),
                ("Tomorrow", "Fri 09:00"),
                ("Next week", "Mon 09:00"),
            ]
        );
        // The evening has passed, and on a Sunday next week is tomorrow.
        let late = presets_at(&at("2026-12-27T20:00"));
        let shown: Vec<_> = late.iter().map(|p| p.label).collect();
        assert_eq!(shown, ["In 1 hour", "In 3 hours", "Tomorrow"]);
        // On a Monday next week is a whole week out.
        let monday = presets_at(&at("2026-12-28T10:00"));
        assert_eq!(monday.last().unwrap().when, "Jan 4 09:00");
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
        assert_eq!(wake_at(tempa_core::now_ms()), None);
        engine.snooze_thread(id, Some(1)).unwrap();
        // Snoozed again after it was found due: the newer snooze holds.
        let due = engine.due_snoozes(tempa_core::now_ms()).unwrap();
        engine.snooze_thread(id, None).unwrap();
        assert_eq!(engine.wake_snoozed(&due, 2).unwrap(), None);
        engine.snooze_thread(id, Some(1)).unwrap();
        let woken = wake_at(tempa_core::now_ms()).unwrap();
        assert!(woken.snoozed_threads.is_empty() && woken.snooze_marks.is_empty());
        assert!(!woken.settle_marks[id].settled);
        engine.snooze_thread("gone", None).unwrap();
        assert!(wake_at(0).unwrap().snoozed_threads.is_empty());
    }
}
