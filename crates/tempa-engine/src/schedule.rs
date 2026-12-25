//! Scheduled workflow runs.
//!
//! A [`WorkflowSchedule`] says when a workflow repeats; the
//! [`WorkflowScheduler`] tracks the next run of every scheduled workflow and
//! reports which are due. It keeps no state on disk: schedules only fire while
//! the app is open, and runs missed while it was closed (or asleep) are not
//! made up. A run that comes due after a long gap fires once, then the next
//! one is counted from that moment.

use std::collections::HashMap;
use std::fmt;

use jiff::civil::{Time, Weekday};
use jiff::{SignedDuration, Timestamp, ZonedDateTime};
use serde::{Deserialize, Serialize};
use tempa_core::TimestampMs;

use crate::settings::WorkflowConfig;

/// Shortest repeat interval, so a typo can't start a thread every minute.
pub const MIN_INTERVAL_MINUTES: u32 = 5;
/// Longest repeat interval: one week.
pub const MAX_INTERVAL_MINUTES: u32 = 7 * 24 * 60;

/// When a workflow repeats, in the computer's local time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowSchedule {
    /// Every `minutes`, counted from when the app opened or the last run.
    Every { minutes: u32 },
    /// Once a day at `hour:minute`; Monday to Friday only when
    /// `weekdays_only` is set.
    Daily {
        hour: u8,
        minute: u8,
        #[serde(default)]
        weekdays_only: bool,
    },
}

impl WorkflowSchedule {
    /// Parses the short form the settings field takes: `every 30m`,
    /// `every 2h`, `daily 09:00` or `weekdays 18:30` (case-insensitive).
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim().to_lowercase();
        let (kind, rest) = text
            .split_once(char::is_whitespace)
            .ok_or_else(|| Self::HINT.to_owned())?;
        let rest = rest.trim();
        match kind {
            "every" => {
                let minutes = parse_interval(rest)?;
                if !(MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(&minutes) {
                    return Err(format!(
                        "Pick an interval between {MIN_INTERVAL_MINUTES} minutes and 7 days."
                    ));
                }
                Ok(Self::Every { minutes })
            }
            "daily" | "weekdays" => {
                let (hour, minute) = parse_clock(rest)?;
                Ok(Self::Daily {
                    hour,
                    minute,
                    weekdays_only: kind == "weekdays",
                })
            }
            _ => Err(Self::HINT.to_owned()),
        }
    }

    const HINT: &'static str =
        "Write the schedule as every 30m, every 2h, daily 09:00 or weekdays 09:00.";

    /// The first run strictly after `after`.
    pub fn next_after(&self, after: &ZonedDateTime) -> ZonedDateTime {
        match *self {
            Self::Every { minutes } => {
                let step = SignedDuration::from_mins(i64::from(minutes.max(1)));
                after.checked_add(step).unwrap_or_else(|_| after.clone())
            }
            Self::Daily {
                hour,
                minute,
                weekdays_only,
            } => {
                let time = Time::new(hour.min(23) as i8, minute.min(59) as i8, 0, 0)
                    .unwrap_or(Time::midnight());
                let mut date = after.date();
                // Eight days always reach a matching weekday.
                for _ in 0..8 {
                    let weekend = matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday);
                    if !(weekdays_only && weekend)
                        && let Ok(run) = date
                            .to_datetime(time)
                            .to_zoned_datetime(after.time_zone().clone())
                        && run > *after
                    {
                        return run;
                    }
                    match date.tomorrow() {
                        Ok(next) => date = next,
                        Err(_) => break,
                    }
                }
                after
                    .checked_add(SignedDuration::from_hours(24))
                    .unwrap_or_else(|_| after.clone())
            }
        }
    }
}

impl fmt::Display for WorkflowSchedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Every { minutes } if minutes % 60 == 0 => write!(f, "every {}h", minutes / 60),
            Self::Every { minutes } => write!(f, "every {minutes}m"),
            Self::Daily {
                hour,
                minute,
                weekdays_only,
            } => {
                let kind = if weekdays_only { "weekdays" } else { "daily" };
                write!(f, "{kind} {hour:02}:{minute:02}")
            }
        }
    }
}

/// T3's shortest interval (`MIN_SCHEDULED_TASK_INTERVAL_MS`).
pub const MIN_TASK_INTERVAL_MINUTES: u32 = 1;
/// How late a run at a set time of day may still start, as T3's
/// `MISSED_FIXED_TIME_GRACE_MS`.
const MISSED_GRACE_MS: i64 = 10 * 60_000;

/// When a scheduled task runs. Times of day are in the computer's time zone;
/// a one-time run is an instant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Schedule {
    Every {
        minutes: u32,
    },
    /// At `hour:minute` on `weekdays` (0 is Sunday; empty is every day).
    At {
        hour: u8,
        minute: u8,
        #[serde(default)]
        weekdays: Vec<u8>,
    },
    Once {
        at: TimestampMs,
    },
}

impl From<WorkflowSchedule> for Schedule {
    fn from(old: WorkflowSchedule) -> Self {
        match old {
            WorkflowSchedule::Every { minutes } => Self::Every { minutes },
            WorkflowSchedule::Daily {
                hour,
                minute,
                weekdays_only,
            } => Self::At {
                hour,
                minute,
                weekdays: if weekdays_only {
                    vec![1, 2, 3, 4, 5]
                } else {
                    Vec::new()
                },
            },
        }
    }
}

/// `at` in the zone of `like`.
fn zoned(at: TimestampMs, like: &ZonedDateTime) -> Option<ZonedDateTime> {
    let instant = Timestamp::from_millisecond(at).ok()?;
    Some(ZonedDateTime::new(instant, like.time_zone().clone()))
}

fn millis(at: &ZonedDateTime) -> TimestampMs {
    at.timestamp().as_millisecond()
}

impl Schedule {
    /// The first run strictly after `from`. An interval keeps the cadence of
    /// `due`, the run that was due, so a late start does not push the later
    /// ones back and passed ones are skipped.
    pub fn next_run(&self, from: &ZonedDateTime, due: Option<TimestampMs>) -> Option<TimestampMs> {
        let now = millis(from);
        match *self {
            Self::Every { minutes } => {
                let step = i64::from(minutes.max(MIN_TASK_INTERVAL_MINUTES)) * 60_000;
                match due {
                    None => now.checked_add(step),
                    Some(due) if now < due => Some(due),
                    Some(due) => now.checked_add(step - (now - due) % step),
                }
            }
            Self::Once { at } => (at > now).then_some(at),
            Self::At {
                hour,
                minute,
                ref weekdays,
            } => {
                let time = Time::new(hour.min(23) as i8, minute.min(59) as i8, 0, 0).ok()?;
                let mut date = from.date().yesterday().ok()?;
                // Nine days always reach every weekday after `from`.
                for _ in 0..9 {
                    let day = date.weekday().to_sunday_zero_offset() as u8;
                    if weekdays.is_empty() || weekdays.contains(&day) {
                        // A time the clock skips moves on by the gap; a
                        // repeated one is taken the first time only.
                        let run = date.to_datetime(time);
                        if let Ok(run) = run.to_zoned_datetime(from.time_zone().clone())
                            && millis(&run) > now
                        {
                            return Some(millis(&run));
                        }
                    }
                    date = date.tomorrow().ok()?;
                }
                None
            }
        }
    }

    /// The run to make for a slot `due` that has come: itself, or `None` when
    /// a time of day was missed by more than the grace period and no later
    /// one is still on time. T3 runs a late interval or one-time task.
    pub fn slot_to_run(&self, due: TimestampMs, now: &ZonedDateTime) -> Option<TimestampMs> {
        if !matches!(self, Self::At { .. }) || millis(now) - due <= MISSED_GRACE_MS {
            return Some(due);
        }
        let from = zoned(millis(now) - MISSED_GRACE_MS - 1, now)?;
        self.next_run(&from, None)
            .filter(|slot| *slot <= millis(now))
    }

    /// Where a time-of-day slot saved in another time zone belongs in the zone
    /// of `now`: the scheduled time nearest to it, when that is still to come.
    pub fn rezoned(&self, slot: TimestampMs, now: &ZonedDateTime) -> Option<TimestampMs> {
        const HALF_DAY: i64 = 12 * 60 * 60_000;
        // The widest gap between two zones, from UTC-12 to UTC+14.
        const MAX_SHIFT: i64 = 26 * 60 * 60_000;
        if !matches!(self, Self::At { .. }) {
            return None;
        }
        let nearest = self.next_run(&zoned(slot - HALF_DAY, now)?, None)?;
        (nearest != slot && nearest > millis(now) && nearest - slot <= MAX_SHIFT).then_some(nearest)
    }
}

/// `30m`, `30 min`, `2h`, `2 hours`, `1h30m`.
fn parse_interval(text: &str) -> Result<u32, String> {
    let bad = || format!("Couldn't read the interval \"{text}\"; try 30m or 2h.");
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.is_empty() {
        return Err(bad());
    }
    let mut total: u32 = 0;
    let mut digits = String::new();
    let mut chars = compact.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        let mut unit = String::from(c);
        while let Some(&next) = chars.peek() {
            if next.is_ascii_digit() {
                break;
            }
            unit.push(next);
            chars.next();
        }
        let value: u32 = digits.parse().map_err(|_| bad())?;
        digits.clear();
        let scale = match unit.as_str() {
            "m" | "min" | "mins" | "minute" | "minutes" => 1,
            "h" | "hr" | "hrs" | "hour" | "hours" => 60,
            "d" | "day" | "days" => 24 * 60,
            _ => return Err(bad()),
        };
        total = value
            .checked_mul(scale)
            .and_then(|v| total.checked_add(v))
            .ok_or_else(bad)?;
    }
    if !digits.is_empty() {
        return Err(bad());
    }
    Ok(total)
}

/// `09:00`, `9:00`, `18:30`.
fn parse_clock(text: &str) -> Result<(u8, u8), String> {
    let bad = || format!("Couldn't read the time \"{text}\"; use 24-hour time like 09:00.");
    let (hour, minute) = text.split_once(':').ok_or_else(bad)?;
    let hour: u8 = hour.trim().parse().map_err(|_| bad())?;
    let minute: u8 = minute.trim().parse().map_err(|_| bad())?;
    if hour > 23 || minute > 59 {
        return Err(bad());
    }
    Ok((hour, minute))
}

/// Tracks the next run of each scheduled workflow while the app is open.
#[derive(Debug, Default)]
pub struct WorkflowScheduler {
    next: HashMap<String, (WorkflowSchedule, ZonedDateTime)>,
}

impl WorkflowScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// The ids of the workflows due at `now`, in settings order. Call it on
    /// a regular tick with the current settings: a workflow seen for the
    /// first time, or whose schedule changed, is counted from `now`, so
    /// nothing fires the moment it is saved or the app opens. Disabled and
    /// removed workflows are forgotten.
    pub fn due(&mut self, workflows: &[WorkflowConfig], now: &ZonedDateTime) -> Vec<String> {
        let mut due = Vec::new();
        let mut seen = HashMap::with_capacity(self.next.len());
        for workflow in workflows {
            let Some(schedule) = workflow.schedule.filter(|_| workflow.enabled) else {
                continue;
            };
            let next = match self.next.remove(&workflow.id) {
                Some((known, at)) if known == schedule => {
                    if *now >= at {
                        due.push(workflow.id.clone());
                        schedule.next_after(now)
                    } else {
                        at
                    }
                }
                _ => schedule.next_after(now),
            };
            seen.insert(workflow.id.clone(), (schedule, next));
        }
        self.next = seen;
        due
    }

    /// [`Self::due`] at the current local time.
    pub fn due_now(&mut self, workflows: &[WorkflowConfig]) -> Vec<String> {
        self.due(workflows, &ZonedDateTime::now())
    }

    /// When `workflow_id` runs next, if it is scheduled and has been seen by
    /// [`Self::due`].
    pub fn next_run(&self, workflow_id: &str) -> Option<&ZonedDateTime> {
        self.next.get(workflow_id).map(|(_, at)| at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;
    use jiff::tz::TimeZone;

    fn at(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> ZonedDateTime {
        date(y, mo, d)
            .at(h, mi, 0, 0)
            .to_zoned_datetime(TimeZone::UTC)
            .unwrap()
    }

    fn workflow(id: &str, schedule: &str) -> WorkflowConfig {
        WorkflowConfig {
            id: id.into(),
            name: id.into(),
            trigger: String::new(),
            prompt: "p".into(),
            enabled: true,
            schedule: Some(WorkflowSchedule::parse(schedule).unwrap()),
            project_id: None,
        }
    }

    #[test]
    fn parses_and_prints_the_short_form() {
        for (text, printed) in [
            ("every 30m", "every 30m"),
            ("Every 2h", "every 2h"),
            ("every 1h30m", "every 90m"),
            ("every 45 minutes", "every 45m"),
            ("every 1 day", "every 24h"),
            ("daily 9:05", "daily 09:05"),
            ("weekdays 18:30", "weekdays 18:30"),
        ] {
            let schedule = WorkflowSchedule::parse(text).unwrap();
            assert_eq!(schedule.to_string(), printed, "{text}");
            assert_eq!(WorkflowSchedule::parse(printed).unwrap(), schedule);
        }
        for bad in [
            "",
            "every",
            "every 2m",
            "every 8d",
            "every soon",
            "every 5",
            "daily 25:00",
            "daily 9",
            "hourly 10",
        ] {
            assert!(WorkflowSchedule::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn next_run_of_each_kind() {
        let every = WorkflowSchedule::Every { minutes: 30 };
        assert_eq!(
            every.next_after(&at(2026, 12, 15, 9, 10)),
            at(2026, 12, 15, 9, 40)
        );

        let daily = WorkflowSchedule::parse("daily 09:00").unwrap();
        assert_eq!(
            daily.next_after(&at(2026, 12, 15, 8, 0)),
            at(2026, 12, 15, 9, 0)
        );
        // Exactly at the time counts as passed.
        assert_eq!(
            daily.next_after(&at(2026, 12, 15, 9, 0)),
            at(2026, 12, 16, 9, 0)
        );

        // 2026-12-18 is a Friday: the next weekday run is Monday the 21st.
        let weekdays = WorkflowSchedule::parse("weekdays 09:00").unwrap();
        assert_eq!(
            weekdays.next_after(&at(2026, 12, 18, 10, 0)),
            at(2026, 12, 21, 9, 0)
        );
        assert_eq!(
            weekdays.next_after(&at(2026, 12, 19, 8, 0)),
            at(2026, 12, 21, 9, 0)
        );
    }

    #[test]
    fn scheduler_fires_once_per_slot_and_skips_missed_runs() {
        let mut scheduler = WorkflowScheduler::new();
        let workflows = vec![workflow("a", "every 30m"), workflow("b", "daily 09:00")];

        // First sight only arms the timers.
        assert!(
            scheduler
                .due(&workflows, &at(2026, 12, 15, 8, 0))
                .is_empty()
        );
        assert_eq!(scheduler.next_run("a"), Some(&at(2026, 12, 15, 8, 30)));
        assert!(
            scheduler
                .due(&workflows, &at(2026, 12, 15, 8, 29))
                .is_empty()
        );
        assert_eq!(scheduler.due(&workflows, &at(2026, 12, 15, 8, 30)), ["a"]);
        assert!(
            scheduler
                .due(&workflows, &at(2026, 12, 15, 8, 31))
                .is_empty()
        );

        // After a long sleep each workflow fires once, then counts from now.
        assert_eq!(
            scheduler.due(&workflows, &at(2026, 12, 15, 14, 2)),
            ["a", "b"]
        );
        assert_eq!(scheduler.next_run("a"), Some(&at(2026, 12, 15, 14, 32)));
        assert_eq!(scheduler.next_run("b"), Some(&at(2026, 12, 16, 9, 0)));
    }

    #[test]
    fn scheduler_rearms_on_change_and_forgets_disabled() {
        let mut scheduler = WorkflowScheduler::new();
        let mut workflows = vec![workflow("a", "every 30m")];
        scheduler.due(&workflows, &at(2026, 12, 15, 8, 0));

        // A changed schedule counts from now instead of firing.
        workflows[0].schedule = Some(WorkflowSchedule::Every { minutes: 60 });
        assert!(
            scheduler
                .due(&workflows, &at(2026, 12, 15, 8, 45))
                .is_empty()
        );
        assert_eq!(scheduler.next_run("a"), Some(&at(2026, 12, 15, 9, 45)));

        workflows[0].enabled = false;
        assert!(
            scheduler
                .due(&workflows, &at(2026, 12, 15, 10, 0))
                .is_empty()
        );
        assert_eq!(scheduler.next_run("a"), None);

        // Workflows without a schedule are never due.
        workflows[0].enabled = true;
        workflows[0].schedule = None;
        assert!(
            scheduler
                .due(&workflows, &at(2026, 12, 16, 10, 0))
                .is_empty()
        );
    }

    fn zone(name: &str) -> TimeZone {
        TimeZone::get(name).unwrap()
    }

    fn local(tz: &str, y: i16, mo: i8, d: i8, h: i8, mi: i8) -> ZonedDateTime {
        date(y, mo, d)
            .at(h, mi, 0, 0)
            .to_zoned_datetime(zone(tz))
            .unwrap()
    }

    fn daily(hour: u8, minute: u8) -> Schedule {
        Schedule::At {
            hour,
            minute,
            weekdays: Vec::new(),
        }
    }

    fn next(schedule: &Schedule, from: &ZonedDateTime) -> String {
        let at = schedule.next_run(from, None).unwrap();
        zoned(at, from).unwrap().datetime().to_string()
    }

    #[test]
    fn a_time_of_day_runs_once_a_day_across_daylight_saving() {
        let tz = "America/New_York";
        // 02:30 does not exist on 8 March 2026: it runs after the gap, and
        // at 02:30 again the next day.
        let schedule = daily(2, 30);
        assert_eq!(
            next(&schedule, &local(tz, 2026, 3, 8, 0, 0)),
            "2026-03-08T03:30:00"
        );
        let after_gap = local(tz, 2026, 3, 8, 3, 30);
        assert_eq!(next(&schedule, &after_gap), "2026-03-09T02:30:00");

        // 01:30 happens twice on 1 November 2026: only the first time runs.
        let schedule = daily(1, 30);
        let first = schedule
            .next_run(&local(tz, 2026, 11, 1, 0, 0), None)
            .unwrap();
        let after = zoned(first, &local(tz, 2026, 11, 1, 0, 0)).unwrap();
        assert_eq!(next(&schedule, &after), "2026-11-02T01:30:00");
        // Also from inside the repeated hour.
        let again = zoned(first + 45 * 60_000, &after).unwrap();
        assert_eq!(next(&schedule, &again), "2026-11-02T01:30:00");
    }

    #[test]
    fn chosen_weekdays_cross_month_and_year_ends() {
        let mondays = Schedule::At {
            hour: 9,
            minute: 0,
            weekdays: vec![1],
        };
        // Thursday 31 December 2026 is followed by Monday 4 January.
        assert_eq!(
            next(&mondays, &local("UTC", 2026, 12, 31, 12, 0)),
            "2027-01-04T09:00:00"
        );
        assert_eq!(
            next(&daily(0, 0), &local("UTC", 2028, 2, 28, 0, 0)),
            "2028-02-29T00:00:00"
        );
        // Exactly at the time counts as passed: a week on.
        assert_eq!(
            next(&mondays, &local("UTC", 2027, 1, 4, 9, 0)),
            "2027-01-11T09:00:00"
        );
    }

    #[test]
    fn an_interval_keeps_its_cadence_over_a_sleep() {
        let every = Schedule::Every { minutes: 30 };
        let due = local("UTC", 2026, 12, 15, 9, 0);
        // Back after 2 h 10 min: the next run stays on the half hour.
        let now = local("UTC", 2026, 12, 15, 11, 10);
        let next = every.next_run(&now, Some(millis(&due))).unwrap();
        assert_eq!(next, millis(&local("UTC", 2026, 12, 15, 11, 30)));
        assert_eq!(every.slot_to_run(millis(&due), &now), Some(millis(&due)));
        // A clock that steps back keeps the slot that was saved.
        let before = local("UTC", 2026, 12, 15, 8, 0);
        assert_eq!(
            every.next_run(&before, Some(millis(&due))),
            Some(millis(&due))
        );
    }

    #[test]
    fn a_missed_time_of_day_is_skipped_after_ten_minutes() {
        let schedule = daily(9, 0);
        let due = millis(&local("UTC", 2026, 12, 14, 9, 0));
        let on_time = local("UTC", 2026, 12, 14, 9, 10);
        assert_eq!(schedule.slot_to_run(due, &on_time), Some(due));
        let late = local("UTC", 2026, 12, 14, 9, 11);
        assert_eq!(schedule.slot_to_run(due, &late), None);
        // Days asleep, back just after today's time: today's runs, once.
        let later = local("UTC", 2026, 12, 17, 9, 5);
        assert_eq!(
            schedule.slot_to_run(due, &later),
            Some(millis(&local("UTC", 2026, 12, 17, 9, 0)))
        );
    }

    #[test]
    fn a_one_time_run_in_the_past_has_no_next_but_is_still_due() {
        let now = local("UTC", 2026, 12, 15, 12, 0);
        let at = millis(&now) - 3_600_000;
        let once = Schedule::Once { at };
        assert_eq!(once.next_run(&now, None), None);
        assert_eq!(once.slot_to_run(at, &now), Some(at));
    }

    #[test]
    fn a_new_time_zone_moves_a_saved_slot_to_its_time_of_day() {
        let schedule = daily(9, 0);
        let slot = millis(&local("Asia/Jakarta", 2026, 12, 15, 9, 0));
        let now = local("Europe/London", 2026, 12, 14, 12, 0);
        assert_eq!(
            schedule.rezoned(slot, &now),
            Some(millis(&local("Europe/London", 2026, 12, 15, 9, 0)))
        );
        // A slot that already fits this zone stays.
        let here = millis(&local("Europe/London", 2026, 12, 15, 9, 0));
        assert_eq!(schedule.rezoned(here, &now), None);
    }
}
