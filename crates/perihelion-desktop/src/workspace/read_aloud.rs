//! Read aloud, as in T3 Code: a reply spoken by the system voice or a cloud one, with a small
//! player above the composer that shows the word being read. A click on a word of the reply
//! goes on from there.

use std::ops::Range;
use std::time::Duration;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::base::TextSelection;
use gpui_kit::{
    HighlightStyle, ListOffset, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
    PlatformInput, StyledText,
};
use perihelion_engine::{speakable, spoken_offset};

use super::*;
use crate::voice::{self, Sound};

mod cloud;

/// What makes the sound of a reading.
enum Voice {
    System(Box<dyn Sound>),
    Cloud(Box<cloud::Cloud>),
}

const POLL: Duration = Duration::from_millis(80);
const SPEEDS: [u16; 4] = [75, 100, 125, 150];
/// Where in the chat's view "Jump to current" puts the word.
const JUMP_TO: f32 = 0.4;

#[derive(Default)]
pub(super) struct ReadAloud {
    reading: Option<Reading>,
    /// The reply still being parsed.
    preparing: Option<ItemId>,
    count: u64,
}

/// Where reading starts.
pub(super) enum From {
    Start,
    /// The words selected in the reply.
    Selection(String),
}

const NOT_READ: &str = "This part of the reply is not read aloud.";

struct Reading {
    id: u64,
    /// The reply and its chat; none for text read by "Start Speaking".
    item: Option<ItemId>,
    thread: Option<ThreadId>,
    paused: bool,
    /// The speed the voice was started with.
    speed: u16,
    text: String,
    /// Where in `text` the voice was started.
    from: usize,
    /// The word being read, in bytes of `text`.
    word: Range<usize>,
    voice: Voice,
}

/// The bytes of `text` that the UTF-16 range `start`, `length` covers.
fn bytes_of(text: &str, start: usize, length: usize) -> Range<usize> {
    let at = |units: usize| {
        let mut seen = 0;
        text.char_indices()
            .find(|(_, c)| {
                seen += c.len_utf16();
                seen > units
            })
            .map_or(text.len(), |(ix, _)| ix)
    };
    at(start)..at(start + length)
}

/// The sentence around `word`, and the word within it.
fn sentence(text: &str, word: &Range<usize>) -> (String, Range<usize>) {
    let ends = |c: char| matches!(c, '.' | '!' | '?' | '\n');
    let start = text[..word.start].rfind(ends).map_or(0, |ix| ix + 1);
    let end = text[word.end..]
        .find(ends)
        .map_or(text.len(), |ix| word.end + ix + 1);
    let line = &text[start..end];
    let lead = line.len() - line.trim_start().len();
    let start = (start + lead).min(word.start);
    let shown = text[start..end].trim_end().to_owned();
    let word = (word.start - start).min(shown.len())..(word.end - start).min(shown.len());
    (shown, word)
}

impl Workspace {
    /// The button beside a finished reply.
    pub(super) fn read_aloud_button(
        &self,
        item: &Item,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.settings.voice.read_aloud || !voice::devices(cx).supported() {
            return None;
        }
        let reading = self.read_aloud.reading.as_ref();
        let on = reading.is_some_and(|r| r.item.as_ref() == Some(&item.id))
            || self.read_aloud.preparing.as_ref() == Some(&item.id);
        let (icon, label) = if on {
            (IconName::CircleStop, "Stop reading")
        } else {
            (IconName::Volume2, "Read aloud")
        };
        let item = item.clone();
        Some(
            Button::new(SharedString::from(format!("read-aloud-{}", item.id)))
                .ghost()
                .xsmall()
                .icon(icon)
                .accessibility_label(label)
                .tooltip(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if on {
                        this.stop_reading(cx);
                    } else {
                        this.read_reply(&item, From::Start, cx);
                    }
                }))
                .into_any_element(),
        )
    }

    pub(super) fn stop_reading(&mut self, cx: &mut Context<Self>) {
        // A reply still being parsed is not read either.
        self.read_aloud.count += 1;
        let preparing = self.read_aloud.preparing.take().is_some();
        if self.read_aloud.reading.take().is_some() || preparing {
            cx.notify();
        }
    }

    /// Ends the reading as the app quits; true if a request for it is under way, which needs
    /// a moment to be stopped and to remove its file.
    pub(super) fn end_reading_for_quit(&mut self, cx: &mut Context<Self>) -> bool {
        let busy = matches!(
            &self.read_aloud.reading,
            Some(Reading { voice: Voice::Cloud(cloud), .. }) if cloud.busy()
        );
        self.stop_reading(cx);
        busy
    }

    /// Goes on from `passage` in the reply being read, or from the `word` in it. Reading stays
    /// where it is when the passage is not read aloud, such as code. `None` if another reply or
    /// none is read.
    fn seek_reading(
        &mut self,
        item: &ItemId,
        passage: &str,
        word: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        let reading = (self.read_aloud.reading.as_ref())
            .filter(|reading| reading.item.as_ref() == Some(item))?;
        let Some(at) = spoken_offset(&reading.text, passage, word) else {
            return Some(false);
        };
        // A word of the piece that plays, at a time the service gave, is only a seek away.
        if matches!(&reading.voice, Voice::Cloud(cloud) if cloud.seek(&reading.text, at)) {
            return Some(true);
        }
        let reading = self.read_aloud.reading.take()?;
        self.read_from(reading.item, reading.thread, reading.text, at, cx);
        Some(true)
    }

    fn read_reply(&mut self, item: &Item, from: From, cx: &mut Context<Self>) {
        if let From::Selection(words) = &from
            && let Some(found) = self.seek_reading(&item.id, words, None, cx)
        {
            if !found {
                self.notice = Some(NOT_READ.into());
                cx.notify();
            }
            return;
        }
        self.stop_reading(cx);
        let asked = self.read_aloud.count;
        let (id, thread) = (item.id.clone(), item.thread_id.clone());
        let (markdown, code) = (item.text.clone(), self.settings.voice.read_code);
        self.read_aloud.preparing = Some(id.clone());
        cx.notify();
        // A hostile reply takes seconds to parse.
        cx.spawn(async move |this, cx| {
            let (text, at) = cx
                .background_spawn(async move {
                    let text = speakable(&markdown, code);
                    let at = match &from {
                        From::Start => Some(0),
                        From::Selection(words) => spoken_offset(&text, words, None),
                    };
                    (text, at)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // Stopped meanwhile.
                if this.read_aloud.count != asked {
                    return;
                }
                this.read_aloud.preparing = None;
                cx.notify();
                if this.open.as_ref().is_none_or(|o| o.thread.id != thread) {
                    return;
                }
                if text.is_empty() {
                    this.notice = Some("There is nothing to read in this reply.".into());
                    return cx.notify();
                }
                let Some(at) = at else {
                    this.notice = Some(NOT_READ.into());
                    return cx.notify();
                };
                this.read_from(Some(id), Some(thread), text, at, cx);
            });
        })
        .detach();
    }

    fn read_from(
        &mut self,
        item: Option<ItemId>,
        thread: Option<ThreadId>,
        text: String,
        from: usize,
        cx: &mut Context<Self>,
    ) {
        let voice = &self.settings.voice;
        let speed = voice.read_speed;
        // Only a reply is sent away, never what "Start Speaking" reads.
        let cloud = item.as_ref().and_then(|_| self.engine.read_cloud(voice));
        let voice = match cloud {
            Some(kind) => Voice::Cloud(Box::new(cloud::Cloud::new(kind, &text, from))),
            None => {
                let speed = f32::from(speed) / 100.;
                match voice::devices(cx).speak(&text[from..], speed, &voice.language) {
                    Ok(sound) => Voice::System(sound),
                    Err(error) => return self.fail("Couldn't read the reply", error),
                }
            }
        };
        self.read_aloud.count += 1;
        let id = self.read_aloud.count;
        self.read_aloud.reading = Some(Reading {
            id,
            item,
            thread,
            paused: false,
            speed,
            text,
            from,
            word: from..from,
            voice,
        });
        if cloud.is_some() {
            self.ask_for_speech(cx);
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let more = this.update(cx, |this, cx| this.follow_reading(id, cx));
                if !matches!(more, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn follow_reading(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let shown = self.panel == Panel::Chat;
        let open = self.open.as_ref().map(|o| o.thread.id.clone());
        let Some(reading) = self.read_aloud.reading.as_mut().filter(|r| r.id == id) else {
            return false;
        };
        // Leaving the thread stops the reading of its reply.
        let here =
            (reading.thread.as_ref()).is_none_or(|thread| shown && open.as_ref() == Some(thread));
        if !here {
            self.stop_reading(cx);
            return false;
        }
        let word = match &reading.voice {
            Voice::Cloud(_) => return self.follow_speech(cx),
            Voice::System(sound) => sound.word(),
        };
        let Some((start, length)) = word else {
            self.stop_reading(cx);
            return false;
        };
        let mut word = bytes_of(&reading.text[reading.from..], start, length);
        word = word.start + reading.from..word.end + reading.from;
        if word != reading.word {
            reading.word = word;
            cx.notify();
        }
        true
    }

    /// Goes on from the word being read with a new voice.
    fn read_on(&mut self, cx: &mut Context<Self>) {
        if let Some(reading) = self.read_aloud.reading.take() {
            let from = reading.word.start.min(reading.text.len());
            self.read_from(reading.item, reading.thread, reading.text, from, cx);
        }
    }

    fn toggle_reading_pause(&mut self, cx: &mut Context<Self>) {
        let speed = self.settings.voice.read_speed;
        let Some(reading) = self.read_aloud.reading.as_mut() else {
            return;
        };
        let system = matches!(reading.voice, Voice::System(_));
        if system && reading.paused && reading.speed != speed {
            return self.read_on(cx);
        }
        reading.paused = !reading.paused;
        match &reading.voice {
            Voice::System(sound) => sound.set_paused(reading.paused),
            Voice::Cloud(cloud) => {
                cloud.set_paused(reading.paused);
                if !reading.paused {
                    self.play_next_piece(cx);
                }
            }
        }
        cx.notify();
    }

    fn set_reading_speed(&mut self, speed: u16, cx: &mut Context<Self>) {
        match self.engine.update_settings(|s| s.voice.read_speed = speed) {
            Ok(settings) => self.settings.voice = settings.voice,
            Err(error) => return self.fail("Couldn't save the reading speed", error),
        }
        // The system voice takes a speed only at the start: go on from the word. A held one
        // takes it when resumed. Speech from a cloud just plays faster or slower.
        match self.read_aloud.reading.as_ref() {
            Some(Reading {
                voice: Voice::Cloud(cloud),
                ..
            }) => cloud.set_speed(speed),
            Some(reading) if !reading.paused => self.read_on(cx),
            _ => {}
        }
        cx.notify();
    }

    /// The row of the reply being read and how far down it the word is.
    // shortcut: the place is the word's share of the text, not where it is laid out.
    fn reading_place(&self) -> Option<(usize, f32)> {
        let reading = self.read_aloud.reading.as_ref()?;
        let open = self.open.as_ref()?;
        let item = reading.item.as_ref()?;
        let ix = open.items.iter().position(|other| other.id == *item)?;
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        let share = reading.word.start as f32 / reading.text.len().max(1) as f32;
        Some((rows.row_for(ix), share))
    }

    /// Whether the word being read is scrolled away, and if so above (`true`) or below.
    fn reading_away(&self) -> Option<bool> {
        let (row, share) = self.reading_place()?;
        let list = &self.transcript_scroll;
        let view = list.viewport_bounds();
        match list.bounds_for_item(row) {
            Some(bounds) => {
                let y = bounds.top() + bounds.size.height * share;
                (y < view.top() || y > view.bottom()).then(|| y < view.top())
            }
            // Not drawn: it is before or after what is.
            None if view.size.height > px(0.) => Some(row < list.logical_scroll_top().item_ix),
            None => None,
        }
    }

    fn jump_to_reading(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((row, share)) = self.reading_place() else {
            return;
        };
        self.scroll_anim = None;
        let list = self.transcript_scroll.clone();
        list.set_follow_mode(gpui_kit::FollowMode::Normal);
        let into = move |list: &gpui_kit::ListState| {
            list.bounds_for_item(row).map(|bounds| {
                (bounds.size.height * share - list.viewport_bounds().size.height * JUMP_TO)
                    .max(px(0.))
            })
        };
        let offset_in_item = into(&list);
        list.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: offset_in_item.unwrap_or(px(0.)),
        });
        // A row not measured yet is placed once it was drawn.
        if offset_in_item.is_none() {
            cx.on_next_frame(window, move |_, _, cx| {
                if let Some(offset_in_item) = into(&list) {
                    list.scroll_to(ListOffset {
                        item_ix: row,
                        offset_in_item,
                    });
                }
                cx.notify();
            });
        }
        cx.notify();
    }

    /// The reply's text, which while it is read takes a click on a word as "go on from here".
    pub(super) fn read_on_click(
        &self,
        item: &Item,
        text: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let read = self
            .read_aloud
            .reading
            .as_ref()
            .is_some_and(|r| r.item.as_ref() == Some(&item.id));
        if !read {
            return text.into_any_element();
        }
        let item = item.clone();
        div()
            .id(SharedString::from(format!("read-from-word-{}", item.id)))
            .test_support()
            .w_full()
            .min_w_0()
            // Links stop the click themselves; a drag selects.
            .on_click(
                cx.listener(move |_, event: &gpui_kit::ClickEvent, window, cx| {
                    let gpui_kit::ClickEvent::Mouse(click) = event else {
                        return;
                    };
                    let moved = click.up.position - click.down.position;
                    if click.down.click_count != 1
                        || click.down.modifiers.modified()
                        || moved.x.abs() > px(3.)
                        || moved.y.abs() > px(3.)
                    {
                        return;
                    }
                    let (at, item) = (click.up.position, item.id.clone());
                    let this = cx.entity();
                    window.defer(cx, move |window, cx| {
                        let word = selection_of_clicks(at, 2, window, cx);
                        let paragraph = selection_of_clicks(at, 3, window, cx);
                        if !word.trim().is_empty() {
                            this.update(cx, |this, cx| {
                                this.seek_reading(&item, &paragraph, Some(&word), cx);
                            });
                        }
                    });
                }),
            )
            .child(text)
            .into_any_element()
    }

    /// "Read from here" for text selected in a reply.
    pub(super) fn read_from_here_button(
        &self,
        item: &Item,
        selected: &str,
        cx: &Context<Self>,
    ) -> Option<Button> {
        if !self.settings.voice.read_aloud || !voice::devices(cx).supported() {
            return None;
        }
        let (item, selected) = (item.clone(), selected.to_owned());
        Some(
            Button::new(SharedString::from(format!("read-from-here-{}", item.id)))
                .outline()
                .xsmall()
                .icon(IconName::Volume2)
                .label("Read from here")
                .accessibility_label("Read from here")
                .on_click(cx.listener(move |this, _, window, cx| {
                    TextSelection::clear(window, cx);
                    this.read_reply(&item, From::Selection(selected.clone()), cx);
                })),
        )
    }

    /// Edit → Start Speaking: reads the selected text.
    pub(super) fn start_speaking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut text = TextSelection::selected_text(window, cx);
        if text.trim().is_empty() {
            text = self.composer.read(cx).selected_value().to_string();
        }
        let text = text.trim().to_owned();
        if text.is_empty() {
            self.notice = Some("Select some text to speak first.".into());
            return cx.notify();
        }
        self.stop_reading(cx);
        self.read_from(None, None, text, 0, cx);
    }

    pub(super) fn render_read_aloud(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let reading = self.read_aloud.reading.as_ref();
        if reading.is_none() && self.read_aloud.preparing.is_none() {
            return None;
        }
        let paused = reading.is_some_and(|r| r.paused);
        let loading =
            reading.is_some_and(|r| matches!(&r.voice, Voice::Cloud(cloud) if cloud.loading()));
        let status = match reading {
            None => "Preparing to read",
            Some(_) if paused => "Paused",
            Some(_) if loading => "Preparing to read",
            Some(_) => "Reading aloud",
        };
        let line = reading.map(|reading| sentence(&reading.text, &reading.word));
        let mark = HighlightStyle {
            background_color: Some(cx.theme().selection),
            ..Default::default()
        };
        let (icon, toggle) = if paused {
            (IconName::Play, "Resume reading")
        } else {
            (IconName::Pause, "Pause reading")
        };
        let now = self.settings.voice.read_speed;
        let speed_label = |speed: u16| format!("{}×", f32::from(speed) / 100.);
        let owner = cx.weak_entity();
        Some(
            h_flex()
                .id("read-aloud-player")
                .test_support()
                .gap_2()
                .items_center()
                .when(reading.is_some(), |this| {
                    this.child(
                        Button::new("read-aloud-pause")
                            .ghost()
                            .xsmall()
                            .icon(icon)
                            .accessibility_label(toggle)
                            .tooltip(toggle)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_reading_pause(cx))),
                    )
                })
                .child(div().flex_none().text_xs().font_medium().child(status))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .line_clamp(3)
                        .text_color(theme::palette(cx).text_secondary)
                        .when_some(line, |this, (line, word)| {
                            this.child(StyledText::new(line).with_highlights([(word, mark)]))
                        }),
                )
                .when_some(self.reading_away(), |this, above| {
                    this.child(
                        Button::new("read-aloud-jump")
                            .outline()
                            .xsmall()
                            .icon(if above {
                                IconName::ArrowUp
                            } else {
                                IconName::ArrowDown
                            })
                            .label("Jump to current")
                            .accessibility_label("Jump to current")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.jump_to_reading(window, cx)),
                            ),
                    )
                })
                .child(
                    Button::new("read-aloud-speed")
                        .ghost()
                        .xsmall()
                        .label(speed_label(now))
                        .accessibility_label("Read-aloud speed")
                        .tooltip("Read-aloud speed")
                        .dropdown_menu(move |menu, _, _| {
                            SPEEDS.into_iter().fold(menu, |menu, speed| {
                                let owner = owner.clone();
                                menu.item(
                                    PopupMenuItem::new(speed_label(speed))
                                        .checked(speed == now)
                                        .on_click(move |_, _, cx| {
                                            let _ = owner.update(cx, |this, cx| {
                                                this.set_reading_speed(speed, cx)
                                            });
                                        }),
                                )
                            })
                        }),
                )
                .child(
                    Button::new("read-aloud-stop")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Square)
                        .accessibility_label("Stop reading")
                        .tooltip("Stop reading")
                        .on_click(cx.listener(|this, _, _, cx| this.stop_reading(cx))),
                )
                .into_any_element(),
        )
    }
}

/// What `count` clicks at `at` select, leaving nothing selected.
fn selection_of_clicks(
    at: gpui_kit::Point<gpui_kit::Pixels>,
    count: usize,
    window: &mut Window,
    cx: &mut App,
) -> String {
    TextSelection::clear(window, cx);
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::default(),
            click_count: count,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::default(),
            click_count: count,
        }),
        cx,
    );
    let selected = TextSelection::selected_text(window, cx);
    TextSelection::clear(window, cx);
    selected
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::{memory_window, window_with_chats};
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};
    use perihelion_engine::CloudKind;
    use std::sync::Arc;

    #[test]
    fn positions_are_utf16_and_the_sentence_holds_the_word() {
        let text = "Ok 🙂. Ship it now. Then rest.";
        let word = bytes_of(text, 12, 2);
        assert_eq!(&text[word.clone()], "it");
        let (line, word) = sentence(text, &word);
        assert_eq!((line.as_str(), &line[word]), ("Ship it now.", "it"));
        assert_eq!(sentence("", &(0..0)), (String::new(), 0..0));
    }

    #[gpui_kit::test]
    fn reading_stops_on_request_and_on_leaving_the_chat(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let fake = voice::fake::Fake::default();
        cx.update(|app| voice::install(Arc::new(fake.clone()), app));
        let reply = Item {
            id: ItemId::generate(),
            thread_id: ids[0].clone(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: "**Done** now.".into(),
            detail: None,
            status: perihelion_core::ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        };
        let speaking = || fake.0.lock().unwrap().speaking;
        let read = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, w, app| {
                owner.update(app, |view, cx| {
                    view.open_thread(&ids[0], w, cx);
                    view.read_reply(&reply, From::Start, cx);
                });
                w.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        // Parsed in the background, and a stop meanwhile holds.
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.read_reply(&reply, From::Start, cx);
                assert!(fake.0.lock().unwrap().spoken.is_empty());
                assert!(view.read_aloud.preparing.is_some(), "offers Stop");
                view.stop_reading(cx);
                assert!(view.read_aloud.preparing.is_none());
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(speaking(), 0);
        read(cx);
        assert_eq!(speaking(), 1);
        assert_eq!(fake.0.lock().unwrap().spoken, ["Done now."]);
        let paused = || fake.0.lock().unwrap().paused;
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            w.click("read-aloud-pause", app);
            assert!(paused());
            // A held voice takes a new speed when it goes on.
            owner.update(app, |view, cx| view.set_reading_speed(125, cx));
            assert_eq!(fake.0.lock().unwrap().spoken.len(), 1);
            w.render_frame(app);
            w.click("read-aloud-pause", app);
            assert_eq!(fake.0.lock().unwrap().spoken.len(), 2);
            assert_eq!(owner.read(app).settings.voice.read_speed, 125);
            // And while it reads, at once.
            owner.update(app, |view, cx| view.set_reading_speed(150, cx));
            assert_eq!(fake.0.lock().unwrap().spoken.len(), 3);
        })
        .unwrap();
        assert_eq!(speaking(), 1, "the old voice was dropped");
        cx.update_window(window, |_, w, app| {
            w.render_frame(app);
            w.click("read-aloud-stop", app);
        })
        .unwrap();
        assert_eq!(speaking(), 0);
        read(cx);
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| view.open_thread(&ids[1], w, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(speaking(), 0);
    }

    #[gpui_kit::test]
    fn a_click_on_a_word_and_read_from_here_go_on_from_there(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let fake = voice::fake::Fake::default();
        cx.update(|app| voice::install(Arc::new(fake.clone()), app));
        let reply = Item {
            id: ItemId::generate(),
            thread_id: ids[0].clone(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: "Alpha bravo charlie delta echo foxtrot.".into(),
            detail: None,
            status: perihelion_core::ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        };
        let spoken = || fake.0.lock().unwrap().spoken.clone();
        let step = |cx: &mut TestAppContext, act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, w, app| {
                w.render_frame(app);
                act(w, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        step(cx, &|w, app| {
            owner.update(app, |view, cx| {
                view.settings.voice.read_aloud = true;
                view.engine.store().insert_item(&reply).unwrap();
                view.open_thread(&ids[0], w, cx);
                view.read_reply(&reply, From::Start, cx);
            });
        });
        let word = SharedString::from(format!("read-from-word-{}", reply.id));
        step(cx, &|w, app| {
            let height = w.find(word.clone()).bounds().size.height;
            w.click_at(word.clone(), gpui_kit::point(px(110.), height / 2.), app);
        });
        step(cx, &|_, _| {});
        let last = spoken().pop().unwrap();
        assert_eq!(spoken().len(), 2, "{:?}", spoken());
        assert!(
            last.ends_with("foxtrot.") && !last.starts_with("Alpha"),
            "{last}"
        );
        assert!(reply.text.contains(&last), "{last}");
        // Code is not read: a click on it, or "Read from here", leaves the voice where it is.
        cx.update(|app| {
            owner.update(app, |view, cx| {
                let seek = |view: &mut Workspace, passage, word, cx: &mut Context<Workspace>| {
                    view.seek_reading(&reply.id, passage, word, cx)
                };
                assert_eq!(
                    seek(view, "bravo --all --now", Some("bravo"), cx),
                    Some(false)
                );
                let words = "bravo --all --now".to_owned();
                view.read_reply(&reply, From::Selection(words), cx);
                assert!(view.read_aloud.reading.is_some());
                assert_eq!(view.notice.take().as_deref(), Some(NOT_READ));
            });
        });
        assert_eq!(spoken().len(), 2, "{:?}", spoken());
        // Selected text offers reading from there.
        step(cx, &|w, app| {
            let actions = w
                .find(SharedString::from(format!("fork-from-{}", reply.id)))
                .bounds();
            let line = actions.top() - px(14.);
            w.drag(
                gpui_kit::point(actions.left() + px(90.), line),
                gpui_kit::point(actions.left() + px(500.), line),
                app,
            );
        });
        step(cx, &|w, app| {
            w.click(
                SharedString::from(format!("read-from-here-{}", reply.id)),
                app,
            );
        });
        step(cx, &|_, _| {});
        let last = spoken().pop().unwrap();
        assert_eq!(spoken().len(), 3, "{:?}", spoken());
        assert!(
            last.ends_with("foxtrot.") && !last.starts_with("Alpha"),
            "{last}"
        );
    }

    #[gpui_kit::test]
    fn start_speaking_reads_the_selection_and_stop_speaking_stops(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let fake = voice::fake::Fake::default();
        cx.update(|app| voice::install(Arc::new(fake.clone()), app));
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.composer.update(cx, |editor, cx| {
                    editor.set_value("Say these words", w, cx);
                    editor.set_selected_range(4..9, cx);
                });
                view.start_speaking(w, cx);
                assert!(view.read_aloud.reading.is_some());
                view.stop_reading(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().spoken, ["these"]);
        assert_eq!(fake.0.lock().unwrap().speaking, 0);
    }

    /// A workspace with one chat, read by `kind` with a fake sound and a fake sender.
    fn cloud_window(
        cx: &mut TestAppContext,
        kind: CloudKind,
    ) -> (
        gpui_kit::Entity<Workspace>,
        gpui_kit::AnyWindowHandle,
        ThreadId,
        voice::fake::Fake,
        [tempfile::TempDir; 2],
    ) {
        let (owner, window, ids, dirs) = memory_window(cx, &["One"]);
        let fake = voice::fake::Fake::default();
        cx.update(|app| voice::install(Arc::new(fake.clone()), app));
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.engine
                    .set_speech_service(kind, "", "", "sk-test")
                    .unwrap();
                view.settings = view
                    .engine
                    .update_settings(|s| {
                        s.voice.read_aloud = true;
                        s.voice.read_cloud = Some(kind);
                    })
                    .unwrap();
                view.open_thread(&ids[0], w, cx);
            });
        })
        .unwrap();
        (owner, window, ids[0].clone(), fake, dirs)
    }

    fn reply(thread: &ThreadId, text: &str) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: thread.clone(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: text.into(),
            detail: None,
            status: perihelion_core::ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        }
    }

    /// Lets the player look at its sound again.
    fn tick(cx: &mut TestAppContext) {
        cx.executor().advance_clock(POLL);
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn a_cloud_voice_asks_one_piece_ahead_and_plays_them_in_order(cx: &mut TestAppContext) {
        let (owner, _window, thread, fake, _dirs) = cloud_window(cx, CloudKind::Xai);
        let long = |word: &str| format!("{}.", format!("{word} ").repeat(150).trim_end());
        let reply = reply(
            &thread,
            &format!("{}\n\n{}\n\n{}", long("one"), long("two"), long("six")),
        );
        let text = |ix: usize| {
            let body = fake.0.lock().unwrap().sent[ix].1.clone();
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["text"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let counts = || {
            let state = fake.0.lock().unwrap();
            (state.sent.len(), state.played.len(), state.speaking)
        };
        cx.update(|app| owner.update(app, |view, cx| view.read_reply(&reply, From::Start, cx)));
        cx.run_until_parked();
        assert_eq!(counts(), (2, 1, 1));
        assert_eq!((text(0), text(1)), (long("one"), long("two")));
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.set_reading_speed(150, cx);
                view.toggle_reading_pause(cx);
            });
        });
        assert_eq!(fake.0.lock().unwrap().rate, 1.5);
        assert!(fake.0.lock().unwrap().paused);
        cx.update(|app| owner.update(app, |view, cx| view.toggle_reading_pause(cx)));
        // The word follows the audio: a tenth of the way through the estimate.
        fake.0.lock().unwrap().seconds = 5.;
        tick(cx);
        cx.update(|app| {
            let word = owner
                .read(app)
                .read_aloud
                .reading
                .as_ref()
                .unwrap()
                .word
                .clone();
            assert!(word.start > 200 && word.end < 400, "{word:?}");
        });
        fake.0.lock().unwrap().ended = true;
        tick(cx);
        assert_eq!(counts(), (3, 2, 1));
        fake.0.lock().unwrap().ended = true;
        tick(cx);
        assert_eq!(counts(), (3, 3, 1));
        fake.0.lock().unwrap().ended = true;
        tick(cx);
        assert_eq!(counts(), (3, 3, 0));
        cx.update(|app| assert!(owner.read(app).read_aloud.reading.is_none()));
    }

    #[gpui_kit::test]
    fn an_exact_word_is_a_seek_and_an_estimated_one_is_asked_again(cx: &mut TestAppContext) {
        for (kind, requests) in [(CloudKind::ElevenLabs, 1), (CloudKind::Xai, 2)] {
            let (owner, _window, thread, fake, _dirs) = cloud_window(cx, kind);
            let reply = reply(&thread, "Alpha bravo. Charlie delta echo foxtrot.");
            cx.update(|app| {
                owner.update(app, |view, cx| view.read_reply(&reply, From::Start, cx));
            });
            cx.run_until_parked();
            cx.update(|app| {
                owner.update(app, |view, cx| {
                    let passage = "Charlie delta echo foxtrot.";
                    let found = view.seek_reading(&reply.id, passage, Some("echo"), cx);
                    assert_eq!(found, Some(true));
                });
            });
            cx.run_until_parked();
            let state = fake.0.lock().unwrap();
            assert_eq!(state.sent.len(), requests, "{kind:?}");
            if requests == 1 {
                assert!((state.seconds - 2.7).abs() < 1e-9, "{}", state.seconds);
            } else {
                // From its sentence, so the voice reads it in context.
                assert!(
                    state.sent[1].1.contains("\"Charlie delta"),
                    "{}",
                    state.sent[1].1
                );
            }
        }
    }

    #[gpui_kit::test]
    fn a_cloud_reading_ends_on_an_error_a_stop_or_another_provider(cx: &mut TestAppContext) {
        let (owner, window, thread, fake, _dirs) = cloud_window(cx, CloudKind::Xai);
        let reply = reply(&thread, "Alpha bravo.");
        let read = |cx: &mut TestAppContext| {
            cx.update(|app| {
                owner.update(app, |view, cx| view.read_reply(&reply, From::Start, cx));
            });
            cx.run_until_parked();
        };
        fake.0.lock().unwrap().status = 429;
        read(cx);
        cx.update(|app| {
            owner.update(app, |view, _| {
                assert!(view.read_aloud.reading.is_none());
                assert_eq!(
                    view.notice.take().as_deref(),
                    Some("Grok TTS reached a usage limit. Try again later.")
                );
            });
        });
        // Stopped while the request is out: it is told to stop and nothing plays.
        fake.0.lock().unwrap().status = 0;
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.read_from(
                    Some(reply.id.clone()),
                    Some(thread.clone()),
                    "Alpha.".into(),
                    0,
                    cx,
                );
                let stop = match &view.read_aloud.reading.as_ref().unwrap().voice {
                    Voice::Cloud(cloud) => cloud.stop_flag(),
                    Voice::System(_) => unreachable!(),
                };
                view.stop_reading(cx);
                assert!(stop.load(std::sync::atomic::Ordering::Relaxed));
            });
        });
        cx.run_until_parked();
        assert!(fake.0.lock().unwrap().played.is_empty());
        // The system voice picked meanwhile gets no more of the reply to the cloud.
        read(cx);
        assert_eq!(fake.0.lock().unwrap().speaking, 1);
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.settings = view
                    .engine
                    .update_settings(|s| s.voice.read_cloud = None)
                    .unwrap();
                cx.notify();
            });
        });
        tick(cx);
        assert_eq!(fake.0.lock().unwrap().speaking, 0);
        // "Start Speaking" never leaves the computer.
        cx.update(|app| {
            owner.update(app, |view, cx| {
                view.settings = view
                    .engine
                    .update_settings(|s| s.voice.read_cloud = Some(CloudKind::Xai))
                    .unwrap();
                cx.notify();
            });
        });
        let sent = fake.0.lock().unwrap().sent.len();
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| {
                view.composer.update(cx, |editor, cx| {
                    editor.set_value("Say this", w, cx);
                    editor.set_selected_range(0..8, cx);
                });
                view.start_speaking(w, cx);
                view.stop_reading(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().spoken, ["Say this"]);
        assert_eq!(fake.0.lock().unwrap().sent.len(), sent);
    }

    #[gpui_kit::test]
    fn a_later_sentence_without_spaces_is_asked_again(cx: &mut TestAppContext) {
        let (owner, _window, thread, fake, _dirs) = cloud_window(cx, CloudKind::ElevenLabs);
        let text = "第一句话。第二句话。第三句话。";
        let reply = reply(&thread, text);
        cx.update(|app| owner.update(app, |view, cx| view.read_reply(&reply, From::Start, cx)));
        cx.run_until_parked();
        let seek = |cx: &mut TestAppContext, word: &str| {
            cx.update(|app| {
                owner.update(app, |view, cx| {
                    let found = view.seek_reading(&reply.id, text, Some(word), cx);
                    assert_eq!(found, Some(true));
                });
            });
            cx.run_until_parked();
        };
        // The first sentence's time is known: the word starts there.
        seek(cx, "第一句话");
        assert_eq!(fake.0.lock().unwrap().sent.len(), 1);
        seek(cx, "第二句话");
        let sent = fake.0.lock().unwrap().sent.clone();
        assert_eq!(sent.len(), 2);
        assert!(
            sent[1].1.contains("\"第二句话。第三句话。\""),
            "{}",
            sent[1].1
        );
    }

    #[gpui_kit::test]
    fn a_reading_held_while_loading_starts_when_resumed(cx: &mut TestAppContext) {
        let (owner, _window, thread, fake, _dirs) = cloud_window(cx, CloudKind::Xai);
        let read = |cx: &mut TestAppContext| {
            cx.update(|app| {
                owner.update(app, |view, cx| {
                    let item = Some(ItemId::generate());
                    view.read_from(item, Some(thread.clone()), "Alpha.".into(), 0, cx);
                });
            });
        };
        let toggle = |cx: &mut TestAppContext| {
            cx.update(|app| owner.update(app, |view, cx| view.toggle_reading_pause(cx)));
        };
        read(cx);
        toggle(cx);
        cx.run_until_parked();
        assert!(fake.0.lock().unwrap().played.is_empty());
        toggle(cx);
        assert_eq!(fake.0.lock().unwrap().played.len(), 1);
        assert!(!fake.0.lock().unwrap().paused);

        // Quitting waits only for a request that is under way.
        let quit = |cx: &mut TestAppContext| {
            cx.update(|app| owner.update(app, |view, cx| view.end_reading_for_quit(cx)))
        };
        assert!(!quit(cx), "what it asked for is here");
        read(cx);
        assert!(quit(cx));
        cx.update(|app| assert!(owner.read(app).read_aloud.reading.is_none()));
    }
}
