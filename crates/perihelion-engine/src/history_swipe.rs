//! Two-finger horizontal trackpad swipes go back and forward, like a browser.
//! Deltas follow the web's sign: negative `dx` swipes back.

/// Travel that goes back or forward once the fingers lift.
const TRIGGER_DISTANCE: f32 = 120.;
/// Movement needed before the gesture picks an axis; first events are often
/// diagonal.
const AXIS_LOCK_DISTANCE: f32 = 8.;
/// Vertical scrolls drift sideways, so a swipe's horizontal travel must clearly
/// dominate once it has moved far enough for its direction to be more than noise.
const HORIZONTAL_DOMINANCE: f32 = 2.;
const DOMINANCE_DISTANCE: f32 = 30.;
const MOMENTUM_SAMPLES: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwipeDirection {
    Back,
    Forward,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwipePhase {
    /// The fingers touched; only this begins a gesture.
    Started,
    Moved,
    /// The fingers lifted; what follows is momentum.
    Ended,
}

/// How far a swipe has come, for the arrow at the edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwipeProgress {
    pub direction: SwipeDirection,
    /// 1 when lifting the fingers would navigate.
    pub progress: f32,
    /// Where the pointer was when the gesture began.
    pub y: f32,
}

#[derive(Debug, Default)]
enum Gesture {
    /// Not a swipe, or one already decided: the rest is ignored.
    #[default]
    Ignored,
    Pending {
        sum_x: f32,
        sum_y: f32,
        y: f32,
    },
    Tracking {
        direction: SwipeDirection,
        distance: f32,
        deltas: Vec<f32>,
        travel_x: f32,
        travel_y: f32,
        y: f32,
    },
}

#[derive(Debug, Default)]
pub struct HistorySwipe {
    gesture: Gesture,
}

fn vertical_scroll(travel_x: f32, travel_y: f32) -> bool {
    travel_x + travel_y >= DOMINANCE_DISTANCE && travel_x <= HORIZONTAL_DOMINANCE * travel_y
}

/// macOS momentum after the fingers lift decays by a near-constant ratio per
/// event; finger movement is noisier. Deltas are signed along the swipe.
pub fn is_momentum_tail(deltas: &[f32]) -> bool {
    let Some(start) = deltas.len().checked_sub(MOMENTUM_SAMPLES) else {
        return false;
    };
    let recent = &deltas[start..];
    if recent.iter().any(|delta| *delta <= 0.) {
        return false;
    }
    let ratios: Vec<f32> = recent.windows(2).map(|w| w[1] / w[0]).collect();
    let low = ratios.iter().copied().fold(f32::MAX, f32::min);
    let high = ratios.iter().copied().fold(f32::MIN, f32::max);
    low >= 0.7 && high < 1. && high - low < 0.1
}

impl HistorySwipe {
    /// Ignores what is left of the current gesture.
    pub fn cancel(&mut self) {
        self.gesture = Gesture::Ignored;
    }

    /// Takes one trackpad scroll. Returns where to navigate, when the swipe
    /// went far enough. `can` says whether there is anywhere to go that way.
    pub fn scroll(
        &mut self,
        phase: SwipePhase,
        dx: f32,
        dy: f32,
        y: f32,
        can: impl Fn(SwipeDirection) -> bool,
    ) -> Option<SwipeDirection> {
        match phase {
            SwipePhase::Started => {
                self.gesture = Gesture::Pending {
                    sum_x: 0.,
                    sum_y: 0.,
                    y,
                }
            }
            SwipePhase::Ended => return self.release(),
            SwipePhase::Moved => {}
        }
        match &mut self.gesture {
            Gesture::Ignored => {}
            Gesture::Pending { sum_x, sum_y, y } => {
                *sum_x += dx;
                *sum_y += dy;
                let (x, down, y) = (sum_x.abs(), sum_y.abs(), *y);
                if x + down < AXIS_LOCK_DISTANCE {
                    return None;
                }
                let direction = if *sum_x < 0. {
                    SwipeDirection::Back
                } else {
                    SwipeDirection::Forward
                };
                self.gesture = if x <= down || vertical_scroll(x, down) || !can(direction) {
                    Gesture::Ignored
                } else {
                    Gesture::Tracking {
                        direction,
                        distance: x,
                        deltas: Vec::new(),
                        travel_x: x,
                        travel_y: down,
                        y,
                    }
                };
            }
            Gesture::Tracking {
                direction,
                distance,
                deltas,
                travel_x,
                travel_y,
                ..
            } => {
                if dx == 0. && dy == 0. {
                    return None;
                }
                *travel_x += dx.abs();
                *travel_y += dy.abs();
                if vertical_scroll(*travel_x, *travel_y) {
                    self.gesture = Gesture::Ignored;
                    return None;
                }
                let along = match direction {
                    SwipeDirection::Back => -dx,
                    SwipeDirection::Forward => dx,
                };
                deltas.push(along);
                if deltas.len() > MOMENTUM_SAMPLES {
                    deltas.remove(0);
                }
                if is_momentum_tail(deltas) {
                    return self.release();
                }
                *distance = (*distance + along).max(0.);
            }
        }
        None
    }

    fn release(&mut self) -> Option<SwipeDirection> {
        match std::mem::take(&mut self.gesture) {
            Gesture::Tracking {
                direction,
                distance,
                ..
            } if distance >= TRIGGER_DISTANCE => Some(direction),
            _ => None,
        }
    }

    pub fn progress(&self) -> Option<SwipeProgress> {
        match &self.gesture {
            Gesture::Tracking {
                direction,
                distance,
                y,
                ..
            } => Some(SwipeProgress {
                direction: *direction,
                progress: (distance / TRIGGER_DISTANCE).min(1.),
                y: *y,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SwipeDirection::{Back, Forward};

    /// A whole gesture of `steps`, and where it navigated.
    fn swipe(steps: &[(f32, f32)], can: bool) -> Option<SwipeDirection> {
        let mut swipe = HistorySwipe::default();
        swipe.scroll(SwipePhase::Started, 0., 0., 0., |_| can);
        for &(dx, dy) in steps {
            if let Some(direction) = swipe.scroll(SwipePhase::Moved, dx, dy, 0., |_| can) {
                return Some(direction);
            }
        }
        swipe.scroll(SwipePhase::Ended, 0., 0., 0., |_| can)
    }

    #[test]
    fn momentum_decays_steadily_and_fingers_do_not() {
        assert!(is_momentum_tail(&[40., 37., 34., 31.3, 28.8]));
        assert!(!is_momentum_tail(&[12., 18., 9., 15., 11.]));
        assert!(!is_momentum_tail(&[40., 37.]));
    }

    #[test]
    fn a_long_horizontal_swipe_goes_that_way_when_there_is_somewhere_to_go() {
        assert_eq!(swipe(&[(-130., 0.)], true), Some(Back));
        assert_eq!(swipe(&[(60., 2.), (61., 0.)], true), Some(Forward));
        assert_eq!(swipe(&[(-119., 0.)], true), None, "too short");
        assert_eq!(swipe(&[(-130., 0.)], false), None, "nowhere to go");
        assert_eq!(
            swipe(&[(-200., 0.), (100., 0.)], true),
            None,
            "swiped back again"
        );
    }

    #[test]
    fn vertical_scrolls_are_never_swipes() {
        assert_eq!(swipe(&[(5., 20.), (-200., 0.)], true), None);
        // Locked sideways by noise, then clearly a scroll.
        assert_eq!(swipe(&[(-9., 0.), (-20., 40.), (-200., 0.)], true), None);
    }

    #[test]
    fn momentum_without_a_touch_is_ignored() {
        let mut swipe = HistorySwipe::default();
        for _ in 0..10 {
            assert_eq!(
                swipe.scroll(SwipePhase::Moved, -50., 0., 0., |_| true),
                None
            );
        }
        assert_eq!(swipe.progress(), None);
    }

    #[test]
    fn progress_fills_to_the_trigger_and_a_momentum_tail_releases() {
        let mut gesture = HistorySwipe::default();
        gesture.scroll(SwipePhase::Started, -60., 0., 7., |_| true);
        let shown = gesture.progress().unwrap();
        assert_eq!((shown.progress, shown.y), (0.5, 7.));
        let mut navigated = None;
        for delta in [40., 37., 34., 31.3, 28.8] {
            navigated = gesture.scroll(SwipePhase::Moved, -delta, 0., 7., |_| true);
        }
        assert_eq!(navigated, Some(Back));
        assert_eq!(gesture.progress(), None);
    }
}
