//! The one way a time of day is written: "Time format" in Settings, and what
//! the computer uses when that says "System default".

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::TimeFormat;

static CHOICE: AtomicU8 = AtomicU8::new(0);
/// The computer's own choice; 24-hour until the app has read it.
static SYSTEM_TWELVE: AtomicBool = AtomicBool::new(false);

/// Takes the "Time format" setting.
pub fn set_time_format(format: TimeFormat) {
    CHOICE.store(format as u8, Ordering::Relaxed);
}

/// Takes what "System default" means on this computer.
pub fn set_system_twelve_hour(twelve: bool) {
    SYSTEM_TWELVE.store(twelve, Ordering::Relaxed);
}

pub fn twelve_hour() -> bool {
    match CHOICE.load(Ordering::Relaxed) {
        choice if choice == TimeFormat::Hour12 as u8 => true,
        choice if choice == TimeFormat::Hour24 as u8 => false,
        _ => SYSTEM_TWELVE.load(Ordering::Relaxed),
    }
}

/// `3:07 PM` or `15:07`.
pub fn format_time(hour: i64, minute: i64, twelve: bool) -> String {
    if !twelve {
        return format!("{hour:02}:{minute:02}");
    }
    let half = if hour < 12 { "AM" } else { "PM" };
    format!("{}:{minute:02} {half}", (hour + 11) % 12 + 1)
}

/// [`format_time`] as the settings ask for it.
pub fn time_of_day(hour: i64, minute: i64) -> String {
    format_time(hour, minute, twelve_hour())
}

#[cfg(test)]
mod tests {
    use super::format_time;

    #[test]
    fn both_clocks_write_midnight_noon_and_the_afternoon() {
        for (hour, minute, twelve, text) in [
            (0, 0, true, "12:00 AM"),
            (12, 0, true, "12:00 PM"),
            (15, 7, true, "3:07 PM"),
            (0, 0, false, "00:00"),
            (15, 7, false, "15:07"),
        ] {
            assert_eq!(format_time(hour, minute, twelve), text);
        }
    }
}
