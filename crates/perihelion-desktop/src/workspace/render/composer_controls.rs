//! Which composer actions the current turn can actually accept.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Primary {
    Send,
    Starting,
    Stop,
}

pub(super) struct Controls {
    pub(super) primary: Primary,
    pub(super) has_draft: bool,
    pub(super) show_follow_ups: bool,
}

impl Controls {
    pub(super) fn new(
        preparing: bool,
        running: bool,
        mut draft: impl Iterator<Item = char>,
    ) -> Self {
        // A turn being prepared has no live agent to stop or steer yet.
        let primary = if preparing {
            Primary::Starting
        } else if running {
            Primary::Stop
        } else {
            Primary::Send
        };
        Self {
            primary,
            has_draft: draft.any(|c| !c.is_whitespace()),
            show_follow_ups: primary == Primary::Stop,
        }
    }

    pub(super) fn hint(&self, attached: bool, enter_sends: bool, mac: bool) -> &'static str {
        match self.primary {
            Primary::Starting => "Preparing this turn…",
            // A worktree being made takes no follow-up yet.
            Primary::Stop if !self.show_follow_ups => {
                "Agent is working. You can draft your next message."
            }
            _ if attached && !self.has_draft => "Add a message to send the attached files.",
            Primary::Stop => "Queue sends after this turn. Steer interrupts it.",
            Primary::Send if enter_sends => "Enter to send · Shift+Enter for a new line",
            Primary::Send if mac => "⌘+Enter to send · Enter for a new line",
            Primary::Send => "Ctrl+Enter to send · Enter for a new line",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_send_needs_text_even_with_attachments() {
        let empty = Controls::new(false, false, "  \n".chars());
        assert_eq!(empty.primary, Primary::Send);
        assert!(!empty.has_draft);
        assert!(!empty.show_follow_ups);
        assert!(empty.hint(true, true, false).contains("attached files"));
        assert!(Controls::new(false, false, "/help".chars()).has_draft);
    }

    #[test]
    fn preparing_has_no_stop_or_queue() {
        let controls = Controls::new(true, false, "follow up".chars());
        assert_eq!(controls.primary, Primary::Starting);
        assert!(!controls.show_follow_ups);
    }

    #[test]
    fn a_running_turn_offers_stop_and_follow_ups() {
        let empty = Controls::new(false, true, " ".chars());
        assert_eq!(empty.primary, Primary::Stop);
        assert!(empty.show_follow_ups);
        assert!(!empty.has_draft);
        assert!(Controls::new(false, true, "next".chars()).has_draft);
    }

    #[test]
    fn idle_hint_matches_platform_and_shortcut() {
        let controls = Controls::new(false, false, "hello".chars());
        assert!(
            controls
                .hint(false, true, true)
                .starts_with("Enter to send")
        );
        assert!(controls.hint(false, false, true).starts_with("⌘+Enter"));
        assert!(controls.hint(false, false, false).starts_with("Ctrl+Enter"));
    }
}
