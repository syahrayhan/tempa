//! Time arithmetic of scheduled tasks. It reads no clock and keeps no state.

use jiff::civil::{Date, Time};
use jiff::{Timestamp, ZonedDateTime};
use perihelion_core::TimestampMs;
use serde::{Deserialize, Serialize};

use crate::clock::time_of_day;

/// The schedule a workflow had before scheduled tasks, kept to read settings
/// saved then.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowSchedule {
    Every {
        minutes: u32,
    },
    Daily {
        hour: u8,
        minute: u8,
        #[serde(default)]
        weekdays_only: bool,
    },
}

/// T3's shortest interval (`MIN_SCHEDULED_TASK_INTERVAL_MS`).
pub const MIN_TASK_INTERVAL_MINUTES: u32 = 1;
/// How late a run at a set time of day may still start, as T3's
/// `MISSED_FIXED_TIME_GRACE_MS`.
const MISSED_GRACE_MS: i64 = 10 * 60_000;
/// The widest gap between two time zones, from UTC-12 to UTC+14.
const MAX_ZONE_SHIFT_MS: i64 = 26 * 60 * 60_000;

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

/// The time now, in the computer's time zone.
pub fn local_now() -> ZonedDateTime {
    ZonedDateTime::now()
}

/// The computer's time zone, as the task form names it.
pub fn time_zone_name() -> String {
    let now = local_now();
    now.time_zone()
        .iana_name()
        .map_or_else(|| "local time".to_owned(), str::to_owned)
}

/// `at` as `2026-12-31 09:00` on this computer's clock.
pub fn local_time_text(at: TimestampMs) -> String {
    zoned(at, &local_now())
        .map(|time| time.strftime("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// How far off `at` is, worded as T3 words a next run.
pub fn relative_due(at: TimestampMs, now: TimestampMs) -> String {
    // Rounded up, then to the nearest hour and day.
    let minutes = (at.saturating_sub(now).max(0) + 59_999) / 60_000;
    let hours = (minutes + 30) / 60;
    match minutes {
        0 => "now".to_owned(),
        1 => "in under a minute".to_owned(),
        2..60 => format!("in {minutes}m"),
        _ if hours < 24 => format!("in {hours}h"),
        _ => format!("in {}d", (hours + 12) / 24),
    }
}

/// Weekday names, Sunday first as [`Schedule::At`] counts them.
pub const WEEKDAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// `at` in the zone of `like`.
pub(crate) fn zoned(at: TimestampMs, like: &ZonedDateTime) -> Option<ZonedDateTime> {
    let instant = Timestamp::from_millisecond(at).ok()?;
    Some(ZonedDateTime::new(instant, like.time_zone().clone()))
}

fn millis(at: &ZonedDateTime) -> TimestampMs {
    at.timestamp().as_millisecond()
}

impl Schedule {
    /// How the task list names it, as T3 does.
    pub fn label(&self) -> String {
        match *self {
            Self::Every { minutes } => format!("Every {minutes} min"),
            Self::Once { at } => format!(
                "Once, {}",
                zoned(at, &local_now())
                    .map(|at| format!(
                        "{} {}",
                        at.date(),
                        time_of_day(at.hour().into(), at.minute().into())
                    ))
                    .unwrap_or_default()
            ),
            Self::At {
                hour,
                minute,
                ref weekdays,
            } => {
                let mut days = weekdays.clone();
                days.retain(|day| *day < 7);
                days.sort_unstable();
                days.dedup();
                let days = match days.as_slice() {
                    [] | [_, _, _, _, _, _, _] => "Daily".to_owned(),
                    [1, 2, 3, 4, 5] => "Weekdays".to_owned(),
                    days => days
                        .iter()
                        .map(|day| WEEKDAY_NAMES[usize::from(*day)])
                        .collect::<Vec<_>>()
                        .join(", "),
                };
                format!("{days} at {}", time_of_day(hour.into(), minute.into()))
            }
        }
    }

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

    /// Where `slot` belongs when it is later than any this schedule could have
    /// set by `now`: the clock was ahead when it was set. `last` is the slot of
    /// the newest run and `ran_on` its date where it ran. A time of day does not
    /// run again on that date, after a clock that stepped back or a changed time
    /// zone, unless it lies too far ahead for either to explain. A slot that was
    /// set before a flight west can still land on that date: see [`Self::rezoned`].
    pub fn brought_back(
        &self,
        slot: TimestampMs,
        last: Option<TimestampMs>,
        ran_on: Option<Date>,
        now: &ZonedDateTime,
    ) -> Option<TimestampMs> {
        let from = match self {
            Self::Once { .. } => return None,
            Self::Every { .. } => None,
            Self::At { .. } => last
                .filter(|last| last.saturating_sub(millis(now)) <= MAX_ZONE_SHIFT_MS)
                .and_then(|last| {
                    // Runs of an earlier version have no date.
                    let ran_on = ran_on.or_else(|| Some(zoned(last, now)?.date()))?;
                    let day = ran_on.tomorrow().ok()?;
                    let midnight = day.at(0, 0, 0, 0);
                    let midnight = midnight.to_zoned_datetime(now.time_zone().clone()).ok()?;
                    zoned(millis(&midnight) - 1, now)
                })
                .filter(|end| millis(end) > millis(now)),
        };
        let next = self.next_run(from.as_ref().unwrap_or(now), None)?;
        (slot > next).then_some(next)
    }

    /// Where a time-of-day slot saved in another time zone belongs in the zone
    /// of `now`: the scheduled time nearest to it, when that is still to come.
    pub fn rezoned(&self, slot: TimestampMs, now: &ZonedDateTime) -> Option<TimestampMs> {
        const HALF_DAY: i64 = 12 * 60 * 60_000;
        if !matches!(self, Self::At { .. }) {
            return None;
        }
        let nearest = self.next_run(&zoned(slot - HALF_DAY, now)?, None)?;
        (nearest != slot && nearest > millis(now) && nearest - slot <= MAX_ZONE_SHIFT_MS)
            .then_some(nearest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;
    use jiff::tz::TimeZone;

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
    fn schedules_and_next_runs_are_worded_as_t3_words_them() {
        let at = |weekdays: &[u8]| Schedule::At {
            hour: 9,
            minute: 30,
            weekdays: weekdays.to_vec(),
        };
        assert_eq!(at(&[]).label(), "Daily at 09:30");
        assert_eq!(at(&[5, 4, 3, 2, 1]).label(), "Weekdays at 09:30");
        assert_eq!(at(&[3, 1]).label(), "Mon, Wed at 09:30");
        assert_eq!(Schedule::Every { minutes: 90 }.label(), "Every 90 min");
        let minutes = |n: i64| relative_due(n * 60_000, 0);
        assert_eq!(relative_due(30_000, 0), "in under a minute");
        assert_eq!(minutes(5), "in 5m");
        assert_eq!(minutes(95), "in 2h");
        assert_eq!(minutes(60 * 36), "in 2d");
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

    /// Where `slot` is moved to, on the clock of `now`.
    fn back(
        schedule: &Schedule,
        slot: &ZonedDateTime,
        last: &ZonedDateTime,
        now: &ZonedDateTime,
    ) -> Option<String> {
        let at = schedule.brought_back(millis(slot), Some(millis(last)), Some(last.date()), now)?;
        Some(zoned(at, now).unwrap().datetime().to_string())
    }

    #[test]
    fn a_clock_that_steps_back_does_not_repeat_a_daily_run() {
        let ran = local("UTC", 2026, 12, 15, 10, 0);
        let slot = local("UTC", 2026, 12, 16, 10, 0);
        let now = local("UTC", 2026, 12, 15, 9, 59);
        assert_eq!(back(&daily(10, 0), &slot, &ran, &now), None);
    }

    #[test]
    fn a_new_time_zone_does_not_repeat_a_run_of_the_same_date() {
        let schedule = daily(10, 0);
        let ran = local("UTC", 2026, 12, 15, 10, 0);
        // An hour later the computer is set to New York, where it is 06:00.
        let now = local("America/New_York", 2026, 12, 15, 6, 0);
        let saved = local("UTC", 2026, 12, 16, 10, 0);
        let moved = schedule.rezoned(millis(&saved), &now).unwrap();
        assert_eq!(
            moved,
            millis(&local("America/New_York", 2026, 12, 16, 10, 0))
        );
        assert_eq!(
            schedule.brought_back(moved, Some(millis(&ran)), Some(ran.date()), &now),
            None
        );
    }

    #[test]
    fn a_flight_west_does_not_repeat_a_weekly_run() {
        let mondays = Schedule::At {
            hour: 9,
            minute: 0,
            weekdays: vec![1],
        };
        // Monday in Auckland is still Sunday in Los Angeles.
        let ran = local("Pacific/Auckland", 2026, 12, 14, 9, 0);
        let saved = local("Pacific/Auckland", 2026, 12, 21, 9, 0);
        let now = local("America/Los_Angeles", 2026, 12, 14, 6, 0);
        assert_eq!(mondays.next_run(&ran, None), Some(millis(&saved)));
        let moved = mondays.rezoned(millis(&saved), &now).unwrap();
        let slot = local("America/Los_Angeles", 2026, 12, 21, 9, 0);
        assert_eq!(moved, millis(&slot));
        assert_eq!(back(&mondays, &slot, &ran, &now), None);
    }

    #[test]
    fn a_clock_that_was_years_ahead_comes_back() {
        let ahead = local("UTC", 2030, 1, 1, 10, 0);
        let slot = local("UTC", 2030, 1, 2, 10, 0);
        let now = local("UTC", 2026, 12, 15, 9, 0);
        assert_eq!(
            back(&daily(10, 0), &slot, &ahead, &now).as_deref(),
            Some("2026-12-15T10:00:00")
        );
    }
}
