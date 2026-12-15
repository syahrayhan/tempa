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
use jiff::{SignedDuration, ZonedDateTime};
use serde::{Deserialize, Serialize};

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
}
