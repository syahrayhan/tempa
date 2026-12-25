//! Read aloud, as in T3 Code: a reply spoken by the system voice, with a small
//! player above the composer that shows the word being read.

use std::ops::Range;
use std::time::Duration;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::{HighlightStyle, StyledText};
use perihelion_engine::speakable;

use super::*;
use crate::voice::{self, Sound};

const POLL: Duration = Duration::from_millis(80);
const SPEEDS: [u16; 4] = [75, 100, 125, 150];

#[derive(Default)]
pub(super) struct ReadAloud {
    reading: Option<Reading>,
    /// The reply still being parsed.
    preparing: Option<ItemId>,
    count: u64,
}

struct Reading {
    id: u64,
    item: ItemId,
    thread: ThreadId,
    text: String,
    /// Where in `text` the voice was started.
    from: usize,
    /// The word being read, in bytes of `text`.
    word: Range<usize>,
    sound: Box<dyn Sound>,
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
        let on = reading.is_some_and(|r| r.item == item.id)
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
                        this.read_reply(&item, cx);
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

    fn read_reply(&mut self, item: &Item, cx: &mut Context<Self>) {
        self.stop_reading(cx);
        let asked = self.read_aloud.count;
        let (id, thread) = (item.id.clone(), item.thread_id.clone());
        let (markdown, code) = (item.text.clone(), self.settings.voice.read_code);
        self.read_aloud.preparing = Some(id.clone());
        // A hostile reply takes seconds to parse.
        cx.spawn(async move |this, cx| {
            let text = cx
                .background_spawn(async move { speakable(&markdown, code) })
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
                this.read_from(id, thread, text, 0, cx);
            });
        })
        .detach();
    }

    fn read_from(
        &mut self,
        item: ItemId,
        thread: ThreadId,
        text: String,
        from: usize,
        cx: &mut Context<Self>,
    ) {
        let voice = &self.settings.voice;
        let speed = f32::from(voice.read_speed) / 100.;
        let sound = match voice::devices(cx).speak(&text[from..], speed, &voice.language) {
            Ok(sound) => sound,
            Err(error) => return self.fail("Couldn't read the reply", error),
        };
        self.read_aloud.count += 1;
        let id = self.read_aloud.count;
        self.read_aloud.reading = Some(Reading {
            id,
            item,
            thread,
            text,
            from,
            word: from..from,
            sound,
        });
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
        // Leaving the thread stops it.
        let word = (shown && open.as_ref() == Some(&reading.thread))
            .then(|| reading.sound.word())
            .flatten();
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

    fn next_reading_speed(&mut self, cx: &mut Context<Self>) {
        let now = self.settings.voice.read_speed;
        let next = SPEEDS.into_iter().find(|&s| s > now).unwrap_or(SPEEDS[0]);
        match self.engine.update_settings(|s| s.voice.read_speed = next) {
            Ok(settings) => self.settings.voice = settings.voice,
            Err(error) => return self.fail("Couldn't save the reading speed", error),
        }
        // The system voice takes a speed only at the start: go on from the word.
        if let Some(reading) = self.read_aloud.reading.take() {
            let from = reading.word.start.min(reading.text.len());
            self.read_from(reading.item, reading.thread, reading.text, from, cx);
        }
    }

    pub(super) fn render_read_aloud(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let reading = self.read_aloud.reading.as_ref()?;
        let (line, word) = sentence(&reading.text, &reading.word);
        let mark = HighlightStyle {
            background_color: Some(cx.theme().selection),
            ..Default::default()
        };
        let speed = format!("{}×", f32::from(self.settings.voice.read_speed) / 100.);
        Some(
            h_flex()
                .id("read-aloud-player")
                .test_support()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .line_clamp(3)
                        .child(StyledText::new(line).with_highlights([(word, mark)])),
                )
                .child(
                    Button::new("read-aloud-speed")
                        .ghost()
                        .xsmall()
                        .label(speed)
                        .accessibility_label("Reading speed")
                        .tooltip("Change the reading speed")
                        .on_click(cx.listener(|this, _, _, cx| this.next_reading_speed(cx))),
                )
                .child(
                    Button::new("read-aloud-stop")
                        .outline()
                        .xsmall()
                        .icon(IconName::CircleStop)
                        .label("Stop")
                        .accessibility_label("Stop reading")
                        .on_click(cx.listener(|this, _, _, cx| this.stop_reading(cx))),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};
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
                    view.read_reply(&reply, cx);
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
                view.read_reply(&reply, cx);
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
        cx.update_window(window, |_, w, app| {
            w.click("read-aloud-speed", app);
            assert_eq!(owner.read(app).settings.voice.read_speed, 125);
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
}
