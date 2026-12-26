//! The chat marker rail: one dash per prompt on the right edge of the
//! transcript, a hover card describing the prompt, ⌘-click bookmarks and
//! ⌥-scroll stepping between prompts.

use std::time::{Duration, Instant};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::{Anchor, ClickEvent, ScrollEvent, anchored, deferred, point};

use super::util::words_of;
use super::*;
use crate::motion::FadeIn as _;

/// Trackpad distance, in pixels, that counts as one marker step.
const WHEEL_STEP: f32 = 40.0;
/// A pause this long ends a scroll gesture and its momentum lock.
const WHEEL_IDLE: Duration = Duration::from_millis(180);
/// Longest prompt preview shown in the hover card.
const PREVIEW_CHARS: usize = 160;
const DAY_MS: i64 = 86_400_000;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Indexes into `items` of the user prompts.
pub(super) fn marker_positions(items: &[Item]) -> Vec<usize> {
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.kind == ItemKind::UserMessage)
        .map(|(ix, _)| ix)
        .collect()
}

/// The marker the reader is at: the last one at or above `top_item`, else the first.
/// When following the live end, the last marker is active even if it cannot
/// reach the top. An incidental match to the bottom during layout is not follow.
pub(super) fn active_marker(
    markers: &[usize],
    top_item: usize,
    following_tail: bool,
) -> Option<usize> {
    if markers.is_empty() {
        return None;
    }
    if following_tail {
        return Some(markers.len() - 1);
    }
    Some(
        markers
            .partition_point(|&item_ix| item_ix <= top_item)
            .saturating_sub(1),
    )
}

/// The marker one step from `active` in direction `dir`, clamped to `0..len`.
pub(super) fn step_marker(len: usize, active: Option<usize>, dir: i32) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match active {
        None if dir > 0 => Some(0),
        None => Some(len - 1),
        Some(active) => {
            let target = (active as i64 + i64::from(dir.signum())).clamp(0, len as i64 - 1);
            Some(target as usize)
        }
    }
}

/// Height of one rail row: 10px, squeezed down to 3px when the thread is long.
pub(super) fn marker_row_height(viewport_h: f32, n: usize) -> f32 {
    if viewport_h <= 0.0 || n == 0 {
        return 10.0;
    }
    ((viewport_h - 48.0) / n as f32).clamp(3.0, 10.0)
}

/// Keep the rail's hit targets on screen even when thousands of prompts no
/// longer fit at the minimum row height. Keep both ends and the active prompt;
/// modifier-scroll still walks the full, unsampled marker index.
fn rail_samples(
    n: usize,
    viewport_h: f32,
    active: Option<usize>,
    bookmarked: &[usize],
) -> Vec<usize> {
    let h = if viewport_h > 0. { viewport_h } else { 600. };
    let limit = (((h - 48.) / 3.).floor() as usize).max(3);
    if n <= limit {
        return (0..n).collect();
    }
    let mut shown = std::collections::BTreeSet::from([0, n - 1]);
    shown.extend(active.filter(|&i| i < n));
    // Preserve bookmarked prompts before spending hit targets on ordinary ones.
    let room = (limit - shown.len()).min(bookmarked.len());
    for slot in 0..room {
        shown.insert(bookmarked[slot * bookmarked.len() / room]);
    }
    let room = limit - shown.len();
    for slot in 1..=room {
        shown.insert(slot * (n - 1) / (room + 1));
    }
    for i in 1..limit - 1 {
        if shown.len() == limit {
            break;
        }
        shown.insert(i * (n - 1) / (limit - 1));
    }
    shown.into_iter().collect()
}

/// Turns ⌥-scroll events into at most one marker step per gesture.
#[derive(Default)]
pub(super) struct MarkerWheel {
    accum: f32,
    locked: bool,
    last: Option<Instant>,
}

impl MarkerWheel {
    /// Feeds one scroll event; returns `-1` (previous marker), `1` (next) or `0`.
    /// A mouse-wheel notch steps at once. A trackpad must travel [`WHEEL_STEP`]
    /// and then stays locked until the gesture, momentum included, goes quiet.
    pub(super) fn feed(&mut self, dy: f32, precise: bool, now: Instant) -> i32 {
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) > WHEEL_IDLE)
        {
            self.accum = 0.0;
            self.locked = false;
        }
        self.last = Some(now);
        if dy == 0.0 {
            return 0;
        }
        if !precise {
            return if dy > 0.0 { -1 } else { 1 };
        }
        if self.locked {
            return 0;
        }
        if self.accum != 0.0 && self.accum.signum() != dy.signum() {
            self.accum = 0.0;
        }
        self.accum += dy;
        if self.accum.abs() >= WHEEL_STEP {
            self.locked = true;
            let dir = if self.accum > 0.0 { -1 } else { 1 };
            self.accum = 0.0;
            return dir;
        }
        0
    }
}

/// One-line preview of a prompt: attachments dropped, whitespace collapsed.
pub(super) fn marker_preview(text: &str) -> String {
    let flat = words_of(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    match flat.char_indices().nth(PREVIEW_CHARS) {
        Some((cut, _)) => format!("{}…", &flat[..cut]),
        None => flat,
    }
}

/// Year, month (1-12) and day of the proleptic Gregorian date `days` after 1970-01-01.
pub(super) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn plural(n: i64, unit: &str) -> String {
    if n == 1 {
        format!("1 {unit} ago")
    } else {
        format!("{n} {unit}s ago")
    }
}

/// `6 days ago (Dec 7, 2026 at 8:05 PM)`: age plus the local wall-clock time.
pub(super) fn format_marker_time(
    now_ms: i64,
    then_ms: i64,
    offset_ms: i64,
    twelve: bool,
) -> String {
    let age = (now_ms - then_ms).max(0);
    let days = age / DAY_MS;
    let relative = match age / 1000 {
        ..60 => "just now".to_string(),
        secs if secs < 3600 => plural(secs / 60, "minute"),
        secs if secs < 86_400 => plural(secs / 3600, "hour"),
        _ if days < 30 => plural(days, "day"),
        _ if days < 365 => plural(days / 30, "month"),
        _ => plural(days / 365, "year"),
    };
    let local = then_ms + offset_ms;
    let (year, month, day) = civil_from_days(local.div_euclid(DAY_MS));
    let minutes_of_day = local.rem_euclid(DAY_MS) / 60_000;
    let (hour, minute) = (minutes_of_day / 60, minutes_of_day % 60);
    format!(
        "{relative} ({} {day}, {year} at {})",
        MONTHS[month as usize - 1],
        perihelion_engine::format_time(hour, minute, twelve)
    )
}

/// The two shortcut lines at the foot of the hover card.
pub(super) fn marker_hints(bookmarked: bool, mac: bool) -> [String; 2] {
    let (modifier, scroll_modifier) = if mac { ("⌘", "⌥") } else { ("Ctrl", "Alt") };
    let action = if bookmarked {
        "remove bookmark"
    } else {
        "bookmark"
    };
    [
        format!("{modifier} + click to {action}"),
        format!("{scroll_modifier} + scroll by marker"),
    ]
}

/// Upper-case first letters of up to two words; empty for a blank name.
pub(super) fn initials(name: &str) -> String {
    name.split_whitespace()
        .take(2)
        .filter_map(|word| word.chars().next())
        .flat_map(char::to_uppercase)
        .collect()
}

fn local_user_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        // shortcut: global git identity, read once on the UI thread; per-repo name ignored
        std::process::Command::new("git")
            .args(["config", "--get", "user.name"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|name| !name.is_empty())
            .or_else(|| std::env::var("USER").ok().filter(|name| !name.is_empty()))
            .or_else(|| {
                std::env::var("USERNAME")
                    .ok()
                    .filter(|name| !name.is_empty())
            })
            .unwrap_or_else(|| "You".to_string())
    })
}

impl Workspace {
    /// The rail of prompt dashes laid over the transcript, or `None` without prompts.
    /// It never blocks the mouse, so the transcript underneath keeps scrolling.
    pub(super) fn render_marker_overlay(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        let markers = &rows.markers;
        let overlay = div()
            .id("transcript-markers")
            .absolute()
            .inset_0()
            .on_scroll(cx.listener(Self::on_marker_scroll));
        if markers.is_empty() {
            return Some(overlay.into_any_element());
        }
        let active = self.current_active_marker(&rows);
        let viewport_h = f32::from(self.transcript_scroll.viewport_bounds().size.height);
        let samples = rail_samples(markers.len(), viewport_h, active, &rows.bookmarked);
        let row_h = marker_row_height(viewport_h, samples.len());

        let mut rail = v_flex()
            .absolute()
            .top_0()
            .bottom_0()
            .right(px(6.))
            .w(px(20.))
            .justify_center()
            .items_end();
        for marker_ix in samples {
            let item_ix = markers[marker_ix];
            let item = &open.items[item_ix];
            let created_at = item.created_at;
            let item_id = item.id.clone();
            let bookmarked = open.bookmarks.contains(&item.id);
            let hovered = self.hovered_marker.as_ref() == Some(&item.id);
            let lit = hovered || active == Some(marker_ix);
            let dash = div().rounded_full().map(|dash| match (lit, bookmarked) {
                (true, true) => dash.w(px(18.)).h(px(2.5)).bg(cx.theme().primary),
                (true, false) => dash.w(px(18.)).h(px(2.5)).bg(cx.theme().foreground),
                (false, true) => dash.w(px(12.)).h(px(2.)).bg(cx.theme().primary),
                (false, false) => dash
                    .w(px(12.))
                    .h(px(2.))
                    .bg(cx.theme().muted_foreground.opacity(0.5)),
            });
            rail = rail.child(
                div()
                    .id(SharedString::from(format!("marker-{}", item.id)))
                    .test_support()
                    .h(px(row_h))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_end()
                    .cursor_pointer()
                    .on_hover(cx.listener({
                        let item_id = item_id.clone();
                        move |this, &entering: &bool, _window, cx| {
                            if entering {
                                this.hovered_marker = Some(item_id.clone());
                            } else if this.hovered_marker.as_ref() == Some(&item_id) {
                                this.hovered_marker = None;
                            }
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        if ev.modifiers().secondary(cx) {
                            this.toggle_marker_bookmark(item_id.clone(), cx);
                        } else {
                            this.smooth_scroll_to(
                                scroll::Destination::Prompt {
                                    ordinal: marker_ix,
                                    id: item_id.clone(),
                                    created_at,
                                },
                                window,
                                cx,
                            );
                        }
                    }))
                    .child(dash)
                    .when(hovered, |row| {
                        row.child(deferred(
                            anchored()
                                .anchor(Anchor::TopLeft)
                                .offset(point(px(-28.), px(-16.)))
                                .snap_to_window_with_margin(px(8.))
                                .child(self.render_marker_card(open, item, bookmarked, cx)),
                        ))
                    }),
            );
        }
        Some(overlay.child(rail).into_any_element())
    }

    fn render_marker_card(
        &self,
        open: &OpenThread,
        item: &Item,
        bookmarked: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let palette = theme::palette(cx);
        let name = local_user_name();
        let letters = initials(name);
        let avatar = div()
            .flex_none()
            .size(px(16.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(palette.accent_surface)
            .text_color(theme.primary)
            .text_size(px(8.))
            .map(|avatar| {
                if letters.is_empty() {
                    avatar.child(Icon::new(IconName::User).small())
                } else {
                    avatar.child(letters)
                }
            });
        let divider = || div().h(px(1.)).w_full().bg(theme.border);
        let icon_slot = |icon: AnyElement| {
            div()
                .flex_none()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .child(icon)
                .into_any_element()
        };
        let meta_row = |lead: AnyElement, text: SharedString| {
            h_flex()
                .gap_2()
                .items_center()
                .child(icon_slot(lead))
                .child(div().flex_1().min_w_0().truncate().child(text))
        };
        let [bookmark_hint, scroll_hint] = marker_hints(bookmarked, cfg!(target_os = "macos"));
        v_flex()
            .w(px(276.))
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .rounded(px(10.))
            .shadow_md()
            .overflow_hidden()
            .text_xs()
            .child(
                div()
                    .px_3p5()
                    .py_2p5()
                    .text_sm()
                    .font_medium()
                    .text_color(theme.foreground)
                    .line_clamp(2)
                    .child(marker_preview(&item.text)),
            )
            .child(divider())
            .child(
                v_flex()
                    .px_3p5()
                    .py_2p5()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(meta_row(avatar.into_any_element(), name.into()))
                    .child(meta_row(
                        Icon::new(IconName::Bot).xsmall().into_any_element(),
                        self.marker_agent_label(open, item),
                    ))
                    .child(meta_row(
                        Icon::new(IconName::Clock).xsmall().into_any_element(),
                        format_marker_time(
                            now_ms(),
                            item.created_at,
                            local_offset_ms(),
                            perihelion_engine::twelve_hour(),
                        )
                        .into(),
                    )),
            )
            .child(divider())
            .child(
                v_flex()
                    .px_3p5()
                    .py_2()
                    .gap_1()
                    .bg(theme.background.opacity(0.35))
                    .text_size(px(11.))
                    .text_color(palette.text_faint)
                    .child(bookmark_hint)
                    .child(scroll_hint),
            )
            .reveal("marker-preview-enter")
    }

    /// The agent that answered `item`: its own session, else the thread's active one.
    fn marker_agent_label(&self, open: &OpenThread, item: &Item) -> SharedString {
        let session = item
            .session_id
            .as_ref()
            .and_then(|id| open.sessions.iter().find(|s| &s.id == id))
            .or_else(|| {
                let active = open.thread.active_session_id.as_ref()?;
                open.sessions.iter().find(|s| &s.id == active)
            });
        session.map_or_else(
            || "Agent".into(),
            |s| {
                let prefix = format!("{}/", s.provider);
                if s.model.starts_with(&prefix) {
                    s.model.clone().into()
                } else {
                    self.agent_label(&s.provider, &s.model)
                }
            },
        )
    }

    fn current_active_marker(&self, rows: &transcript::Rows) -> Option<usize> {
        let top = self.transcript_scroll.logical_scroll_top().item_ix;
        let item = rows.entries.get(top).map_or(usize::MAX, |row| row.item());
        active_marker(
            &rows.markers,
            item,
            self.transcript_scroll.is_following_tail(),
        )
    }

    /// Scrolls to the prompt before or after the one being read.
    pub(super) fn step_prompt(&mut self, step: i32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        let markers = &rows.markers;
        // A second notch should step from the requested prompt, not whichever
        // row happens to be passing through the viewport at this frame.
        let active = self
            .scroll_anim
            .as_ref()
            .and_then(|(target, _)| target.marker(open, &rows))
            .or_else(|| self.current_active_marker(&rows));
        if let Some(target) = step_marker(markers.len(), active, step) {
            let item = &open.items[markers[target]];
            self.smooth_scroll_to(
                scroll::Destination::Prompt {
                    ordinal: target,
                    id: item.id.clone(),
                    created_at: item.created_at,
                },
                window,
                cx,
            );
        }
    }

    /// ⌥-scroll over the transcript steps between prompts; other scrolls fall through.
    fn on_marker_scroll(&mut self, ev: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !ev.modifiers.alt {
            self.handle_transcript_wheel(ev, window, cx);
            return;
        }
        self.deferred_upward_wheel = None;
        cx.stop_propagation();
        let dy = f32::from(ev.delta.pixel_delta(window.line_height()).y);
        let step = self
            .marker_wheel
            .feed(dy, ev.delta.precise(), Instant::now());
        if step == 0 {
            return;
        }
        self.step_prompt(step, window, cx);
    }

    fn toggle_marker_bookmark(&mut self, id: ItemId, cx: &mut Context<Self>) {
        match self.engine.toggle_item_bookmark(&id) {
            Ok(now_bookmarked) => {
                if let Some(open) = &mut self.open {
                    open.transcript.changed(open.items.len());
                    if now_bookmarked {
                        open.bookmarks.insert(id);
                    } else {
                        open.bookmarks.remove(&id);
                    }
                }
            }
            Err(error) => self.fail("Couldn't bookmark the message", error),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 951_782_400_000; // 2000-02-29 00:00:00 UTC
    const HOUR: i64 = 3_600_000;

    fn item(kind: ItemKind) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: ThreadId::generate(),
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            kind,
            text: String::new(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        }
    }

    #[test]
    fn long_rail_fits_and_keeps_both_ends_and_the_current_prompt() {
        for active in [0, 1, 782, 9_998, 9_999] {
            let shown = rail_samples(10_000, 348., Some(active), &[42, 900]);
            assert_eq!(shown.len(), 100);
            assert_eq!(shown.first(), Some(&0));
            assert_eq!(shown.last(), Some(&9_999));
            assert!(shown.contains(&active));
            assert!(shown.contains(&42) && shown.contains(&900));
            assert!(shown.windows(2).all(|pair| pair[0] < pair[1]));
        }
        assert_eq!(rail_samples(3, 348., None, &[]), [0, 1, 2]);
        assert!(rail_samples(0, 0., None, &[]).is_empty());
    }

    #[test]
    fn positions_are_user_messages_only() {
        let items = [
            item(ItemKind::UserMessage),
            item(ItemKind::AssistantMessage),
            item(ItemKind::AssistantMessage),
            item(ItemKind::UserMessage),
        ];
        assert_eq!(marker_positions(&items), vec![0, 3]);
        assert!(marker_positions(&[]).is_empty());
    }

    #[test]
    fn active_marker_is_last_at_or_above_top() {
        let markers = [2, 5, 9];
        assert_eq!(active_marker(&markers, 0, false), Some(0));
        assert_eq!(active_marker(&markers, 2, false), Some(0));
        assert_eq!(active_marker(&markers, 4, false), Some(0));
        assert_eq!(active_marker(&markers, 5, false), Some(1));
        assert_eq!(active_marker(&markers, 100, false), Some(2));
        assert_eq!(active_marker(&markers, 2, true), Some(2));
        assert_eq!(active_marker(&[], 3, false), None);
        assert_eq!(active_marker(&[], 3, true), None);
    }

    #[test]
    fn step_marker_clamps() {
        assert_eq!(step_marker(0, None, 1), None);
        assert_eq!(step_marker(0, Some(0), -1), None);
        assert_eq!(step_marker(4, None, 1), Some(0));
        assert_eq!(step_marker(4, None, -1), Some(3));
        assert_eq!(step_marker(4, Some(1), 1), Some(2));
        assert_eq!(step_marker(4, Some(1), -1), Some(0));
        assert_eq!(step_marker(4, Some(0), -1), Some(0));
        assert_eq!(step_marker(4, Some(3), 1), Some(3));
    }

    #[test]
    fn row_height_squeezes_between_3_and_10() {
        assert_eq!(marker_row_height(0.0, 5), 10.0);
        assert_eq!(marker_row_height(-1.0, 5), 10.0);
        assert_eq!(marker_row_height(800.0, 0), 10.0);
        assert_eq!(marker_row_height(800.0, 10), 10.0);
        assert_eq!(marker_row_height(248.0, 40), 5.0);
        assert_eq!(marker_row_height(300.0, 1000), 3.0);
    }

    #[test]
    fn wheel_notch_steps_immediately_and_never_locks() {
        let mut wheel = MarkerWheel::default();
        let t = Instant::now();
        assert_eq!(wheel.feed(1.0, false, t), -1);
        assert_eq!(wheel.feed(-1.0, false, t), 1);
        assert_eq!(wheel.feed(2.0, false, t), -1);
        assert_eq!(wheel.feed(0.0, false, t), 0);
    }

    #[test]
    fn wheel_trackpad_accumulates_then_locks_through_momentum() {
        let mut wheel = MarkerWheel::default();
        let t = Instant::now();
        assert_eq!(wheel.feed(15.0, true, t), 0);
        assert_eq!(wheel.feed(15.0, true, t + Duration::from_millis(16)), 0);
        assert_eq!(wheel.feed(15.0, true, t + Duration::from_millis(32)), -1);
        // Momentum events keep arriving: locked, no more steps.
        for i in 3..30 {
            assert_eq!(wheel.feed(30.0, true, t + Duration::from_millis(16 * i)), 0);
        }
        assert_eq!(
            wheel.feed(-50.0, true, t + Duration::from_millis(16 * 30)),
            0
        );
    }

    #[test]
    fn wheel_unlocks_after_idle_gap() {
        let mut wheel = MarkerWheel::default();
        let t = Instant::now();
        assert_eq!(wheel.feed(-50.0, true, t), 1);
        assert_eq!(wheel.feed(-50.0, true, t + Duration::from_millis(100)), 0);
        assert_eq!(wheel.feed(-50.0, true, t + Duration::from_millis(400)), 1);
    }

    #[test]
    fn wheel_idle_gap_clears_partial_accumulation() {
        let mut wheel = MarkerWheel::default();
        let t = Instant::now();
        assert_eq!(wheel.feed(30.0, true, t), 0);
        // 200ms pause resets the 30px, so another 30px is not enough.
        assert_eq!(wheel.feed(30.0, true, t + Duration::from_millis(200)), 0);
        assert_eq!(wheel.feed(30.0, true, t + Duration::from_millis(216)), -1);
    }

    #[test]
    fn wheel_sign_flip_restarts_accumulation() {
        let mut wheel = MarkerWheel::default();
        let t = Instant::now();
        assert_eq!(wheel.feed(30.0, true, t), 0);
        assert_eq!(wheel.feed(-30.0, true, t + Duration::from_millis(10)), 0);
        assert_eq!(wheel.feed(-30.0, true, t + Duration::from_millis(20)), 1);
    }

    #[test]
    fn preview_strips_attachments_and_collapses_whitespace() {
        assert_eq!(
            marker_preview("@src/main.rs @README.md\nfix   the\n\tbug  now"),
            "fix the bug now"
        );
        assert_eq!(marker_preview("   "), "");
    }

    #[test]
    fn preview_truncates_on_char_boundary() {
        let long = "é".repeat(200);
        let preview = marker_preview(&long);
        assert_eq!(preview.chars().count(), 161);
        assert!(preview.ends_with('…'));
        let exact = "é".repeat(160);
        assert_eq!(marker_preview(&exact), exact);
    }

    #[test]
    fn civil_from_days_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(11_017), (2000, 3, 1));
    }

    #[test]
    fn marker_time_leap_day_and_noon() {
        assert_eq!(
            format_marker_time(T0, T0, 0, true),
            "just now (Feb 29, 2000 at 12:00 AM)"
        );
        assert_eq!(
            format_marker_time(T0 + 12 * HOUR, T0 + 12 * HOUR, 0, true),
            "just now (Feb 29, 2000 at 12:00 PM)"
        );
    }

    #[test]
    fn marker_time_negative_offset_crosses_day_boundary() {
        // 03:30 UTC at UTC-5 is 22:30 on the previous day.
        let then = T0 + 3 * HOUR + 30 * 60_000;
        assert_eq!(
            format_marker_time(then, then, -5 * HOUR, true),
            "just now (Feb 28, 2000 at 10:30 PM)"
        );
        // And a positive offset can cross forward into the next year.
        let nye = 946_684_800_000 - HOUR; // 1999-12-31 23:00 UTC
        assert_eq!(
            format_marker_time(nye, nye, 2 * HOUR, true),
            "just now (Jan 1, 2000 at 1:00 AM)"
        );
    }

    #[test]
    fn marker_time_relative_labels() {
        let rel = |age: i64| {
            let text = format_marker_time(T0 + age, T0, 0, true);
            text.split(" (").next().unwrap().to_string()
        };
        assert_eq!(rel(0), "just now");
        assert_eq!(rel(59_000), "just now");
        assert_eq!(rel(60_000), "1 minute ago");
        assert_eq!(rel(5 * 60_000), "5 minutes ago");
        assert_eq!(rel(HOUR), "1 hour ago");
        assert_eq!(rel(3 * HOUR), "3 hours ago");
        assert_eq!(rel(DAY_MS), "1 day ago");
        assert_eq!(rel(6 * DAY_MS), "6 days ago");
        assert_eq!(rel(29 * DAY_MS), "29 days ago");
        assert_eq!(rel(30 * DAY_MS), "1 month ago");
        assert_eq!(rel(75 * DAY_MS), "2 months ago");
        assert_eq!(rel(364 * DAY_MS), "12 months ago");
        assert_eq!(rel(365 * DAY_MS), "1 year ago");
        assert_eq!(rel(800 * DAY_MS), "2 years ago");
        // Clock skew: a prompt from the future reads as just now.
        assert_eq!(
            format_marker_time(T0 - 5000, T0, 0, true)
                .split(" (")
                .next(),
            Some("just now")
        );
    }

    #[test]
    fn marker_time_matches_example() {
        // Dec 7, 2026 20:05 UTC, six days before Dec 13.
        let then = (20_794 * DAY_MS) + 20 * HOUR + 5 * 60_000;
        assert_eq!(civil_from_days(20_794), (2026, 12, 7));
        assert_eq!(
            format_marker_time(then + 6 * DAY_MS, then, 0, true),
            "6 days ago (Dec 7, 2026 at 8:05 PM)"
        );
    }

    #[test]
    fn hints_cover_platform_and_state() {
        assert_eq!(
            marker_hints(false, true),
            ["⌘ + click to bookmark", "⌥ + scroll by marker"]
        );
        assert_eq!(
            marker_hints(true, true),
            ["⌘ + click to remove bookmark", "⌥ + scroll by marker"]
        );
        assert_eq!(
            marker_hints(false, false),
            ["Ctrl + click to bookmark", "Alt + scroll by marker"]
        );
        assert_eq!(
            marker_hints(true, false),
            ["Ctrl + click to remove bookmark", "Alt + scroll by marker"]
        );
    }

    #[test]
    fn initials_take_two_words_uppercased() {
        assert_eq!(initials("Rayhan Aswiansyah"), "RA");
        assert_eq!(initials("rayhan"), "R");
        assert_eq!(initials("  ada   king  lovelace "), "AK");
        assert_eq!(initials("élan vital"), "ÉV");
        assert_eq!(initials("   "), "");
        assert_eq!(initials(""), "");
    }
}
