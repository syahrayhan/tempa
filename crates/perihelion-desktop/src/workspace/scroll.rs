//! Interruptible navigation on the transcript's variable-height list.
use super::*;

// GPUI's public scrollbar maximum excludes the list's layout padding.
pub(super) const PAD_TOP: gpui_kit::Rems = gpui_kit::rems(1.5);
pub(super) const PAD_BOTTOM: gpui_kit::Rems = gpui_kit::rems(1.);
pub(super) const ROW_HINT: Pixels = px(72.);
const TRAVEL_TIME: Duration = Duration::from_millis(280);
const MAX_WHEEL_WAIT: Duration = Duration::from_millis(750);

/// An upward wheel delta crossing into a predecessor whose measured height
/// is still a parser placeholder. Keep the current viewport until the
/// predecessor has a real height, then reapply from this known boundary.
pub(super) struct DeferredUpwardWheel {
    thread: ThreadId,
    previous: ItemId,
    origin: gpui_kit::ListOffset,
    distance: Pixels,
    started: std::time::Instant,
    frame_ticket: Rc<()>,
}

/// Navigation targets history items, not cached list rows: folding a trace
/// can move a message while the animation is in flight.
#[derive(Clone)]
pub(super) enum Destination {
    Tail,
    Prompt {
        ordinal: usize,
        id: ItemId,
        created_at: i64,
    },
    Message {
        thread: ThreadId,
        source: perihelion_core::ReplyContext,
    },
    /// A match of "Find", in a message or a plan.
    Found {
        thread: ThreadId,
        id: ItemId,
    },
}

impl Destination {
    // A late tool event can insert an item above a prompt without changing
    // its marker ordinal. If even the ordinal changes, identify the clicked
    // prompt amongst those with the same timestamp, not by scanning history.
    pub(super) fn marker(&self, open: &OpenThread, rows: &transcript::Rows) -> Option<usize> {
        let Self::Prompt {
            ordinal,
            id,
            created_at,
        } = self
        else {
            return None;
        };
        if rows
            .markers
            .get(*ordinal)
            .is_some_and(|&i| open.items[i].id == *id)
        {
            return Some(*ordinal);
        }
        let first = rows
            .markers
            .partition_point(|&i| open.items[i].created_at < *created_at);
        rows.markers[first..]
            .iter()
            .take_while(|&&i| open.items[i].created_at == *created_at)
            .position(|&i| open.items[i].id == *id)
            .map(|n| first + n)
    }

    fn item(&self, open: &OpenThread, rows: &transcript::Rows) -> Option<usize> {
        match self {
            Self::Prompt { .. } => self.marker(open, rows).map(|marker| rows.markers[marker]),
            Self::Message { thread, source } if thread == &open.thread.id => {
                source.resolve(thread, &open.items)
            }
            Self::Found { thread, id } if thread == &open.thread.id => {
                open.items.iter().position(|item| item.id == *id)
            }
            _ => None,
        }
    }
}

impl Workspace {
    pub(super) fn handle_transcript_wheel(
        &mut self,
        event: &gpui_kit::ScrollEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        // Match GPUI List's wheel unit. Trackpad events already carry pixels.
        let delta = event.delta.pixel_delta(px(20.)).y;
        if delta == px(0.) {
            return;
        }
        let Some(open) = self.open.as_ref() else {
            return;
        };
        self.transcript_wheel_revision = self.transcript_wheel_revision.wrapping_add(1);
        self.scroll_anim = None;
        let list = &self.transcript_scroll;
        if delta < px(0.) {
            self.deferred_upward_wheel = None;
            if !list.is_following_tail() {
                let revision = self.revision;
                let wheel_revision = self.transcript_wheel_revision;
                let padding = (PAD_TOP + PAD_BOTTOM).to_pixels(window.rem_size());
                let view = cx.entity().downgrade();
                // The list handles this same wheel event after the overlay.
                // Re-enable following only if the reader actually requests
                // downward motion and the list then reaches its current end.
                cx.defer(move |app| {
                    let _ = view.update(app, |this, cx| {
                        if this.revision == revision
                            && this.transcript_wheel_revision == wheel_revision
                            && this.transcript_is_at_end(padding)
                        {
                            this.transcript_scroll
                                .set_follow_mode(gpui_kit::FollowMode::Tail);
                            cx.notify();
                        }
                    });
                });
            }
            return;
        }
        // "Pause" would let GPUI re-engage following on a layout alone if
        // reflow or short provisional content temporarily puts us at the end.
        list.set_follow_mode(gpui_kit::FollowMode::Normal);
        let origin = list.logical_scroll_top();
        let now = cx.background_executor().now();
        if let Some(waiting) = self.deferred_upward_wheel.as_mut()
            && waiting.thread == open.thread.id
            && waiting.origin == origin
            && now - waiting.started < MAX_WHEEL_WAIT
        {
            waiting.distance += delta;
            cx.stop_propagation();
            return;
        }
        self.deferred_upward_wheel = None;
        if delta <= origin.offset_in_item {
            return;
        }
        let Some(previous_row) = origin.item_ix.checked_sub(1) else {
            return;
        };
        let rows = open.transcript.sync(open, list);
        let Some(previous) = rows
            .entries
            .get(previous_row)
            .map(|row| &open.items[row.item()].id)
        else {
            return;
        };
        if !open
            .transcript
            .retain_wheel_markdown(previous_row, previous)
        {
            return;
        }
        self.deferred_upward_wheel = Some(DeferredUpwardWheel {
            thread: open.thread.id.clone(),
            previous: previous.clone(),
            origin,
            distance: delta,
            started: now,
            frame_ticket: Rc::new(()),
        });
        cx.stop_propagation();
        self.resume_wheel_on_next_frame(window, cx);
    }

    fn transcript_is_at_end(&self, padding: Pixels) -> bool {
        let list = &self.transcript_scroll;
        list.is_scrolled_to_end().unwrap_or_else(|| {
            // Earlier, offscreen rows may not be measured at this width,
            // but the laid-out footer can still establish the visible end.
            list.item_count()
                .checked_sub(1)
                .and_then(|footer| list.bounds_for_item(footer))
                .is_some_and(|footer| {
                    footer.bottom() + padding <= list.viewport_bounds().bottom() + px(1.)
                })
        })
    }

    fn resume_wheel_on_next_frame(&self, window: &Window, cx: &Context<Self>) {
        let Some(waiting) = &self.deferred_upward_wheel else {
            return;
        };
        let ticket = waiting.frame_ticket.clone();
        let view = cx.entity().downgrade();
        window.on_next_frame(move |window, app| {
            let _ = view.update(app, |this, cx| {
                if this
                    .deferred_upward_wheel
                    .as_ref()
                    .is_some_and(|waiting| Rc::ptr_eq(&waiting.frame_ticket, &ticket))
                {
                    this.resume_upward_wheel(window, cx);
                }
            });
        });
    }

    fn resume_upward_wheel(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(waiting) = self.deferred_upward_wheel.take() else {
            return;
        };
        if cx.background_executor().now() - waiting.started >= MAX_WHEEL_WAIT {
            return;
        }
        let Some(open) = self
            .open
            .as_ref()
            .filter(|open| open.thread.id == waiting.thread)
        else {
            return;
        };
        let list = &self.transcript_scroll;
        if list.logical_scroll_top() != waiting.origin {
            return;
        }
        let rows = open.transcript.sync(open, list);
        let previous = waiting.origin.item_ix - 1;
        if !rows
            .entries
            .get(previous)
            .is_some_and(|row| open.items[row.item()].id == waiting.previous)
        {
            return;
        }
        // bounds_for_item only reports rows at or after the anchor. Peek at
        // the preceding row without a draw, then restore the exact anchor.
        list.scroll_to(gpui_kit::ListOffset {
            item_ix: previous,
            offset_in_item: px(0.),
        });
        let measured = list
            .bounds_for_item(previous)
            .map(|bounds| bounds.size.height);
        list.scroll_to(waiting.origin);
        if let Some(height) = measured {
            // Stay clear of any other unmeasured row. A larger continuing
            // gesture will move further through the ordinary list handler.
            let stable_distance = waiting.distance.min(height + waiting.origin.offset_in_item);
            list.scroll_by(-stable_distance);
            cx.notify();
        } else {
            self.deferred_upward_wheel = Some(waiting);
            self.resume_wheel_on_next_frame(window, cx);
        }
    }

    pub(super) fn smooth_scroll_to(
        &mut self,
        target: Destination,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.transcript_wheel_revision = self.transcript_wheel_revision.wrapping_add(1);
        self.deferred_upward_wheel = None;
        self.scroll_anim = None; // dropping the old task cancels it before the next frame
        self.transcript_scroll
            .set_follow_mode(gpui_kit::FollowMode::Normal);
        self.unfold_destination(&target);
        let padding = (PAD_TOP + PAD_BOTTOM).to_pixels(window.rem_size());
        if cx.reduce_motion() {
            self.scroll_frame(&target, 1., padding);
            cx.notify();
            return;
        }
        let started = cx.background_executor().now();
        let mut previous = 0.;
        let moving = target.clone();
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(8))
                    .await;
                let elapsed = cx.background_executor().now() - started;
                let t = (elapsed.as_secs_f32() / TRAVEL_TIME.as_secs_f32()).min(1.);
                let running = this.update(cx, |this, cx| {
                    let done = t >= 1. || cx.reduce_motion();
                    // Apply the remaining part of the original cubic ease-out
                    // to the *current* distance. Measuring newly visible rows
                    // can shift either endpoint between frames.
                    let part = if done {
                        1.
                    } else {
                        1. - ((1. - t) / (1. - previous)).powi(3)
                    };
                    let valid = this.scroll_frame(&moving, part, padding);
                    if done || !valid {
                        this.scroll_anim = None;
                    }
                    cx.notify();
                    !done && valid
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
                previous = t;
            }
        });
        self.scroll_anim = Some((target, task));
    }

    /// Opens the fold that hides where the reader wants to go.
    fn unfold_destination(&mut self, target: &Destination) {
        let Some(open) = &mut self.open else { return };
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        let Some(item) = target.item(open, &rows) else {
            return;
        };
        // "Tool calls in chat" may leave the message out: it shows for the
        // reader who jumps to it, as in T3 Code.
        let rows = if rows.shows(item) {
            rows
        } else {
            open.transcript.reveal(&open.items[item].id);
            open.transcript.sync(open, &self.transcript_scroll)
        };
        if let Some(reply) = rows.folded_under(item) {
            open.expanded_runs.insert(open.items[reply].id.clone());
            open.transcript.changed(item);
        }
    }

    fn scroll_frame(&self, target: &Destination, part: f32, padding: Pixels) -> bool {
        let list = &self.transcript_scroll;
        let origin = list.logical_scroll_top();
        let start = list.scroll_px_offset_for_scrollbar();
        let bottom = list.max_offset_for_scrollbar().y + padding;
        let end_y = match target {
            Destination::Tail if part >= 1. => {
                list.set_follow_mode(gpui_kit::FollowMode::Tail);
                return true;
            }
            Destination::Tail => -bottom,
            Destination::Prompt { .. }
            | Destination::Message { .. }
            | Destination::Found { .. } => {
                let Some(open) = &self.open else { return false };
                let rows = open.transcript.sync(open, list);
                let Some(item) = target.item(open, &rows) else {
                    return false;
                };
                let at = gpui_kit::ListOffset {
                    item_ix: rows.row_for(item),
                    offset_in_item: px(0.),
                };
                // ListState doesn't expose its height-tree lookup directly. Set
                // the logical anchor and read its pixel coordinate in this same
                // update (no intervening layout/paint). On the last frame leave
                // that exact anchor in place, including for never-measured rows.
                let origin_h = list.bounds_for_item(origin.item_ix).map(|b| b.size.height);
                list.scroll_to(at);
                if part >= 1. {
                    return true;
                }
                let target_y = list.scroll_px_offset_for_scrollbar().y;
                // A width change clears GPUI's off-screen height hints. Never
                // traverse a cold stretch as if hundreds of rows were 0px.
                let gap = at.item_ix.abs_diff(origin.item_ix);
                if gap > 1 && (target_y - start.y).abs() < ROW_HINT * gap as f32 {
                    let origin_h = origin_h.unwrap_or(ROW_HINT).max(px(1.));
                    let from = origin.item_ix as f64
                        + f64::from((origin.offset_in_item / origin_h).clamp(0., 1.));
                    let pos = from + (at.item_ix as f64 - from) * f64::from(part);
                    let ix = pos.floor() as usize;
                    // Read the chosen row's actual height from the virtual tree
                    // if known. Otherwise GPUI measures just this new viewport.
                    let top = |i| {
                        list.scroll_to(gpui_kit::ListOffset {
                            item_ix: i,
                            offset_in_item: px(0.),
                        });
                        -list.scroll_px_offset_for_scrollbar().y
                    };
                    let h = top(ix + 1) - top(ix);
                    list.scroll_to(gpui_kit::ListOffset {
                        item_ix: ix,
                        offset_in_item: if h > px(0.) { h } else { ROW_HINT } * pos.fract() as f32,
                    });
                    return true;
                }
                target_y
            }
        };
        list.set_offset_from_scrollbar(gpui_kit::point(
            start.x,
            start.y + (end_y - start.y) * part,
        ));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn marker_clicks_travel_retarget_and_yield_to_input(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{base::Root, test::TestWindowExt as _};

        let data = tempfile::tempdir().unwrap();
        let project_dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(project_dir.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Marker fixture", Isolation::ProjectRoot)
            .unwrap();
        // No model probes: this interaction is entirely offline.
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        let mut markers = Vec::new();
        for i in 0..48 {
            for (j, kind) in [ItemKind::UserMessage, ItemKind::AssistantMessage]
                .into_iter()
                .enumerate()
            {
                let id = ItemId::generate();
                let text = if j == 0 {
                    markers.push(SharedString::from(format!("marker-{id}")));
                    format!("Prompt {i}")
                } else {
                    "A wrapped answer with multiple paragraphs.\n\n".repeat(1 + i % 6)
                };
                engine
                    .store()
                    .insert_item(&Item {
                        id,
                        thread_id: thread.id.clone(),
                        kind,
                        text,
                        run_id: None,
                        session_id: None,
                        run_ordinal: 0,
                        detail: None,
                        status: ItemStatus::Completed,
                        run_status: None,
                        created_at: (i * 2 + j) as i64,
                    })
                    .unwrap();
            }
        }
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(gpui_kit::size(px(1100.), px(700.)), |w, cx| {
            let ws = cx.new(|cx| Workspace::new(engine, data.path().into(), w, cx));
            view = Some(ws.clone());
            Root::new(ws, w, cx)
        });
        let view = view.unwrap();
        macro_rules! frame {
            ($w:ident, $cx:ident, $body:expr) => {{
                cx.run_until_parked();
                cx.update_window(handle.into(), |_, $w, $cx| {
                    $w.render_frame($cx);
                    $body
                })
                .unwrap()
            }};
        }
        let list = frame!(w, app, view.read(app).transcript_scroll.clone());
        let position = || list.logical_scroll_top().item_ix;
        let bottom = position();
        assert!(bottom > 80);
        frame!(w, app, w.click(markers[0].clone(), app));
        assert_eq!(position(), bottom, "no jump on mouse-up");

        macro_rules! advance {
            ($ms:expr) => {{
                cx.run_until_parked();
                cx.background_executor
                    .advance_clock(Duration::from_millis($ms));
                cx.run_until_parked();
            }};
        }
        advance!(48);
        let halfway = position();
        assert!(halfway > 0 && halfway < bottom - 15);

        // No stale completion from the first click, even after its deadline.
        frame!(w, app, w.click(markers[36].clone(), app));
        let reversed_at = list.logical_scroll_top().item_ix;
        advance!(48);
        assert!(list.logical_scroll_top().item_ix > reversed_at);
        // An older item arriving late changes both the target's item index
        // and its marker ordinal. Finish at the original ID, not its neighbor.
        frame!(
            w,
            app,
            view.update(app, |ws, cx| {
                let open = ws.open.as_mut().unwrap();
                let mut late = open.items[1].clone();
                late.id = ItemId::generate();
                late.kind = ItemKind::UserMessage;
                open.items.insert(2, late);
                open.transcript.changed(2);
                cx.notify();
            })
        );
        advance!(300);
        frame!(w, app, ());
        assert_eq!(
            list.logical_scroll_top(),
            gpui_kit::ListOffset {
                item_ix: 73,
                offset_in_item: px(0.)
            }
        );
        assert!(!list.is_following_tail());

        // A streamed delta invalidates a row's measurement but must not
        // steal the settled reader's anchor.
        frame!(
            w,
            app,
            view.update(app, |ws, cx| {
                let open = ws.open.as_mut().unwrap();
                let tail = open.items.len() - 1;
                open.items[tail]
                    .text
                    .push_str("\n\nAnother streamed paragraph.");
                open.transcript.changed(tail);
                cx.notify();
            })
        );
        frame!(w, app, ());
        assert_eq!(list.logical_scroll_top().item_ix, 73);

        frame!(w, app, w.click(markers[2].clone(), app));
        advance!(32);
        frame!(
            w,
            app,
            w.scroll(
                "transcript",
                gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(32.))),
                app
            )
        );
        let interrupted = list.logical_scroll_top();
        advance!(300);
        frame!(w, app, ());
        assert_eq!(list.logical_scroll_top(), interrupted);

        cx.update(|app| app.set_reduce_motion(true));
        frame!(w, app, w.click(markers[8].clone(), app));
        assert_eq!(
            list.logical_scroll_top(),
            gpui_kit::ListOffset {
                item_ix: 17,
                offset_in_item: px(0.)
            }
        );
        frame!(w, app, w.click("scroll-to-bottom", app));
        assert!(list.is_following_tail());
    }
}
