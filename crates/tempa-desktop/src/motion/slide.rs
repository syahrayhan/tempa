//! Panels that slide in and out over the time picked in Settings.
//!
//! The layout around a panel moves once, when the panel opens or closes. Only
//! the panel's own content travels, so the chat is not laid out again on each
//! frame and a terminal gets its new size once.

use super::*;

/// The longest time the setting offers.
pub(crate) const MAX_PANEL_MS: u16 = 400;

/// How long panels take. Zero, the default, means they are there at once, and
/// so does a system that asks for less motion.
pub(crate) fn panel_time(setting_ms: u16, cx: &App) -> Duration {
    if cx.reduce_motion() {
        return Duration::ZERO;
    }
    Duration::from_millis(setting_ms.min(MAX_PANEL_MS).into())
}

/// One panel. `Key` names what the panel belongs to: another chat or page
/// shows its panel as it is, without a slide.
pub(crate) struct Slide<Key> {
    target: Option<(Key, bool)>,
    from: f32,
    started: Option<Instant>,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl<Key> Default for Slide<Key> {
    fn default() -> Self {
        Self {
            target: None,
            from: 0.,
            started: None,
            bounds: Rc::new(Cell::new(None)),
        }
    }
}

impl<Key: PartialEq> Slide<Key> {
    fn update(&mut self, key: Key, open: bool, now: Instant, time: Duration) -> f32 {
        let before = self.shown(now, time);
        match &self.target {
            // A panel that turns around goes on from where it is.
            Some((was, was_open)) if *was == key => {
                if *was_open != open {
                    self.from = before;
                    self.started = Some(now);
                }
            }
            _ => self.started = None,
        }
        self.target = Some((key, open));
        self.shown(now, time)
    }

    /// The share of the panel on screen.
    fn shown(&mut self, now: Instant, time: Duration) -> f32 {
        let end = match &self.target {
            Some((_, true)) => 1.,
            _ => 0.,
        };
        let Some(started) = self.started else {
            return end;
        };
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= time {
            self.started = None;
            return end;
        }
        let t = ease_out(elapsed.as_secs_f32() / time.as_secs_f32());
        self.from + (end - self.from) * t
    }

    pub(crate) fn frame(
        &mut self,
        key: Key,
        open: bool,
        time: Duration,
        window: &Window,
        cx: &App,
    ) -> SlideFrame {
        let shown = self.update(key, open, cx.background_executor().now(), time);
        if self.started.is_some() {
            window.request_animation_frame();
        }
        SlideFrame {
            open,
            shown,
            bounds: self.bounds.clone(),
        }
    }
}

pub(crate) struct SlideFrame {
    open: bool,
    shown: f32,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl SlideFrame {
    pub(crate) fn shown(&self) -> f32 {
        self.shown
    }

    /// Whether a closed panel is still on its way out; draw it with [`Self::leave`].
    pub(crate) fn leaving(&self) -> bool {
        !self.open && self.shown > 0. && self.bounds.get().is_some()
    }

    /// The open panel, sliding in from `edge` of the room it already has.
    pub(crate) fn enter(&self, edge: Edge, child: AnyElement) -> AnyElement {
        let bounds = self.bounds.clone();
        div()
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(self.moved(edge).child(child))
            .child(
                // Canvas has no hitbox, focus handle or accessibility node.
                canvas(move |area, _, _| bounds.set(Some(area)), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .into_any_element()
    }

    /// The closed panel, sliding out over the layout that took its room. It
    /// takes no clicks.
    pub(crate) fn leave(&self, edge: Edge, child: AnyElement) -> Option<AnyElement> {
        let last = self.bounds.get().filter(|_| self.leaving())?;
        Some(
            div()
                .absolute()
                .left(last.left())
                .top(last.top())
                .w(last.size.width)
                .h(last.size.height)
                .overflow_hidden()
                .child(self.moved(edge).child(child))
                .child(div().absolute().inset_0().occlude())
                .into_any_element(),
        )
    }

    fn moved(&self, edge: Edge) -> gpui_kit::Div {
        let away = relative(self.shown - 1.);
        let content = div().absolute().size_full();
        match edge {
            Edge::Left => content.top_0().left(away),
            Edge::Right => content.top_0().right(away),
            Edge::Top => content.left_0().top(away),
            Edge::Bottom => content.left_0().bottom(away),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIME: Duration = Duration::from_millis(200);

    #[test]
    fn a_panel_slides_only_when_it_opens_or_closes() {
        let start = Instant::now();
        let mut panel = Slide::default();
        assert_eq!(panel.update("a", true, start, TIME), 1., "first look");
        assert_eq!(panel.update("a", false, start, TIME), 1.);
        let half = start + TIME / 2;
        let leaving = panel.update("a", false, half, TIME);
        assert!(leaving > 0. && leaving < 1.);
        assert_eq!(panel.update("a", true, half, TIME), leaving, "turns around");
        assert_eq!(panel.update("a", true, half + TIME, TIME), 1.);
        assert!(panel.started.is_none(), "no more frames once it is there");
        assert_eq!(
            panel.update("b", false, half + TIME, TIME),
            0.,
            "other chat"
        );
    }

    #[test]
    fn no_time_means_at_once() {
        let start = Instant::now();
        let mut panel = Slide::default();
        panel.update((), false, start, Duration::ZERO);
        assert_eq!(panel.update((), true, start, Duration::ZERO), 1.);
        assert_eq!(panel.update((), false, start, Duration::ZERO), 0.);
        assert!(panel.started.is_none());
    }
}
