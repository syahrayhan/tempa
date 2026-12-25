//! Press twice to change something on the host: the first press arms the control and changes
//! its words, the second one runs exactly what was armed. T3 Code's `useInlineActionConfirm`.

use std::time::{Duration, Instant};

use perihelion_git::PrAction;

/// How long a control stays armed.
pub(super) const ARMED_FOR: Duration = Duration::from_millis(3000);

/// Which control, and what it would do: the action carries the method and the head commit on
/// screen, so a refresh that changes either one asks again.
/// A step that is not a change on the host, such as updating the branch, has no action.
pub(super) type ConfirmKey = (&'static str, Option<PrAction>);

#[derive(Default)]
pub(super) struct Confirm {
    armed: Option<(ConfirmKey, Instant)>,
}

impl Confirm {
    /// `true` means run it: this press is the second one, in time.
    pub(super) fn press(&mut self, key: ConfirmKey, now: Instant) -> bool {
        if self.is_armed(&key, now) {
            self.armed = None;
            true
        } else {
            self.armed = Some((key, now));
            false
        }
    }

    pub(super) fn is_armed(&self, key: &ConfirmKey, now: Instant) -> bool {
        self.armed
            .as_ref()
            .is_some_and(|(armed, at)| armed == key && now.duration_since(*at) < ARMED_FOR)
    }

    pub(super) fn any(&self) -> bool {
        self.armed.is_some()
    }

    pub(super) fn disarm(&mut self) {
        self.armed = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merge(head: &str) -> ConfirmKey {
        (
            "merge",
            Some(PrAction::Merge {
                method: perihelion_git::MergeMethod::Squash,
                head: head.into(),
            }),
        )
    }

    #[test]
    fn only_a_second_press_of_the_same_control_in_time_runs() {
        let mut confirm = Confirm::default();
        let start = Instant::now();
        assert!(!confirm.press(merge("a"), start));
        assert!(confirm.press(merge("a"), start + Duration::from_secs(2)));
        // It is disarmed once it ran.
        assert!(!confirm.press(merge("a"), start + Duration::from_secs(2)));

        confirm.disarm();
        assert!(!confirm.press(merge("a"), start));
        assert!(!confirm.press(merge("a"), start + ARMED_FOR));

        // Another control, another head commit and a disarm all ask again.
        assert!(!confirm.press(("close", Some(PrAction::Close)), start));
        assert!(!confirm.press(merge("a"), start));
        assert!(!confirm.press(merge("b"), start));
        confirm.disarm();
        assert!(!confirm.press(merge("b"), start));
        assert!(!confirm.press(("menu-merge", merge("b").1), start));
    }
}
