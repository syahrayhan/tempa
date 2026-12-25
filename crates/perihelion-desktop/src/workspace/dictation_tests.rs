use std::sync::Arc;

use super::super::shortcuts::tests::window_with_chats;
use super::*;
use crate::voice::fake::Fake;
use gpui_kit::{AnyWindowHandle, TestAppContext, test::TestWindowExt as _};

type Owner = Entity<Workspace>;

struct Setup {
    owner: Owner,
    window: AnyWindowHandle,
    ids: Vec<ThreadId>,
    fake: Fake,
    _dirs: Box<dyn std::any::Any>,
}

fn setup(cx: &mut TestAppContext, destination: Option<Destination>) -> Setup {
    let (owner, window, ids, dirs) = window_with_chats(cx, &["One", "Two"]);
    let fake = Fake::default();
    cx.update(|app| voice::install(Arc::new(fake.clone()), app));
    cx.update_window(window, |_, w, app| {
        owner.update(app, |view, cx| {
            view.settings = view
                .engine
                .update_settings(|s| s.voice.destination = destination)
                .unwrap();
            view.open_thread(&ids[0], w, cx);
            view.composer.update(cx, |input, cx| {
                input.focus(w, cx);
                // Typed, so the cursor is after it.
                input.replace("Please".to_owned(), w, cx);
            });
        });
        w.render_frame(app);
    })
    .unwrap();
    Setup {
        owner,
        window,
        ids,
        fake,
        _dirs: Box::new(dirs),
    }
}

impl Setup {
    fn step(&self, cx: &mut TestAppContext, act: impl FnOnce(&mut Window, &mut App)) {
        cx.update_window(self.window, |_, w, app| {
            act(w, app);
            w.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(self.window, |_, w, app| w.render_frame(app))
            .unwrap();
    }

    fn click(&self, cx: &mut TestAppContext, id: &'static str) {
        self.step(cx, |w, app| w.click(id, app));
    }

    fn draft(&self, cx: &mut TestAppContext) -> String {
        cx.update(|app| self.owner.read(app).composer.read(app).value().to_string())
    }

    /// The text and files waiting in the draft of chat `ix`.
    fn parked(&self, cx: &mut TestAppContext, ix: usize) -> (String, Vec<String>) {
        cx.update(|app| {
            let draft = self.owner.read(app).drafts.get(&self.ids[ix]);
            draft.map_or_else(Default::default, |d| (d.text.clone(), d.files.clone()))
        })
    }

    fn notice(&self, cx: &mut TestAppContext) -> String {
        cx.update(|app| {
            let notice = self.owner.read(app).notice.clone();
            notice.map_or_else(String::new, |n| n.to_string())
        })
    }

    fn update<R>(
        &self,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> R {
        cx.update_window(self.window, |_, w, app| {
            self.owner.update(app, |view, cx| act(view, w, cx))
        })
        .unwrap()
    }

    /// Records in chat One, ends it with `stop`, then at once opens chat Two
    /// and records there, before One's answer is in.
    fn stop_then_record_elsewhere(&self, cx: &mut TestAppContext, stop: &'static str) {
        let two = self.ids[1].clone();
        let (owner, window) = (self.owner.clone(), self.window);
        self.step(cx, move |w, app| {
            w.click(stop, app);
            owner.update(app, |view, cx| view.open_thread(&two, w, cx));
            w.render_frame(app);
            w.click("dictate", app);
            assert_eq!(window, w.window_handle());
        });
    }

    fn open_microphones(&self) -> usize {
        self.fake.0.lock().unwrap().open
    }
}

#[gpui_kit::test]
fn without_a_destination_the_button_opens_setup_and_records_nothing(cx: &mut TestAppContext) {
    let t = setup(cx, None);
    t.click(cx, "dictate");
    cx.update(|app| assert!(t.owner.read(app).panel == Panel::Settings));
    assert!(t.fake.0.lock().unwrap().opened.is_empty());
}

#[gpui_kit::test]
fn stop_writes_at_the_cursor_and_sends_nothing(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    assert_eq!(t.open_microphones(), 1);
    cx.executor().advance_clock(Duration::from_millis(250));
    cx.run_until_parked();
    t.click(cx, "dictation-stop");
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please ship the fix");
    cx.update(|app| {
        let view = t.owner.read(app).engine.thread_view(&t.ids[0]).unwrap();
        assert!(view.items.is_empty(), "nothing was sent");
    });
}

#[gpui_kit::test]
fn escape_discards_and_leaving_the_chat_keeps_what_was_said(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    t.step(cx, |w, app| w.press("escape", app));
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please");

    t.click(cx, "dictate");
    assert_eq!(t.open_microphones(), 1);
    cx.update_window(t.window, |_, w, app| {
        t.owner
            .update(app, |view, cx| view.open_thread(&t.ids[1], w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.parked(cx, 0).0, "Please ship the fix");
    assert_eq!(t.draft(cx), "");
}

#[gpui_kit::test]
fn the_shortcut_toggles_and_a_hold_ends_on_release(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let chord = if cfg!(target_os = "macos") {
        "cmd-shift-d"
    } else {
        "ctrl-shift-d"
    };
    let press = |cx: &mut TestAppContext| t.step(cx, |w, app| w.press(chord, app));
    let release = |cx: &mut TestAppContext| {
        cx.update_window(t.window, |_, _, app| {
            t.owner
                .update(app, |view, cx| view.dictation_key_released(cx));
        })
        .unwrap();
        cx.run_until_parked();
    };
    // A tap keeps recording; the next tap stops.
    press(cx);
    release(cx);
    assert_eq!(t.open_microphones(), 1);
    press(cx);
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please ship the fix");
    release(cx);

    cx.update(|app| {
        t.owner.update(app, |view, _| {
            view.settings.voice.shortcut = perihelion_engine::ShortcutMode::Hold;
        })
    });
    // Key down alone: `press` also lets go.
    cx.update_window(t.window, |_, w, app| {
        t.owner
            .update(app, |view, cx| view.toggle_dictation(true, w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 1);
    release(cx);
    assert_eq!(t.open_microphones(), 0);
}

#[gpui_kit::test]
fn a_refused_microphone_offers_system_settings(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.fake.0.lock().unwrap().deny_microphone = true;
    t.click(cx, "dictate");
    assert!(t.fake.0.lock().unwrap().opened.is_empty());
    cx.update(|app| {
        let dictation = &t.owner.read(app).dictation;
        assert!(dictation.denied.is_some() && dictation.sessions.is_empty());
    });
}

#[gpui_kit::test]
fn off_hides_the_button_and_ignores_the_shortcut(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Off));
    cx.update_window(t.window, |_, w, app| {
        assert!(w.try_find("dictate").is_none());
        w.press("cmd-shift-d", app);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(t.fake.0.lock().unwrap().opened.is_empty());
}

#[test]
fn a_recording_is_written_only_to_be_attached() {
    let written = write_recording(&[1, 2, 3]).unwrap();
    let path = written.0.clone().unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        perihelion_engine::wav(&[1, 2, 3])
    );
    // Nobody took it, as when the workspace went during the write.
    drop(written);
    assert!(!path.exists() && !path.parent().unwrap().exists());
}

#[gpui_kit::test]
fn one_chats_words_never_reach_another(cx: &mut TestAppContext) {
    for (cleanup, stop) in [
        (false, "dictation-stop"),
        (true, "dictation-stop"),
        (false, "send"),
        (true, "send"),
    ] {
        let t = setup(cx, Some(Destination::Mac));
        t.update(cx, |view, _, _| view.settings.voice.cleanup = cleanup);
        t.click(cx, "dictate");
        t.stop_then_record_elsewhere(cx, stop);
        assert_eq!(t.parked(cx, 0).0, "Please ship the fix", "{cleanup} {stop}");
        assert_eq!(t.draft(cx), "");
        assert_eq!(t.open_microphones(), 1, "Two is still recording");
        cx.update(|app| {
            let engine = &t.owner.read(app).engine;
            for id in &t.ids {
                assert!(engine.thread_view(id).unwrap().items.is_empty());
            }
        });
        if stop == "send" {
            assert!(t.notice(cx).contains("waits in “One”"), "{}", t.notice(cx));
        }
    }
}

#[gpui_kit::test]
fn a_recording_left_behind_is_attached_to_its_own_chat(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.update(cx, |view, w, cx| view.start_dictation(None, false, w, cx));
    cx.run_until_parked();
    t.step(cx, |_, _| {});
    t.stop_then_record_elsewhere(cx, "dictation-stop");
    let (_, files) = t.parked(cx, 0);
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(files[0].ends_with("recording.wav"));
    cx.update(|app| assert!(t.owner.read(app).attached_files.is_empty()));
    std::fs::remove_file(&files[0]).unwrap();
}

#[gpui_kit::test]
fn words_for_a_chat_that_is_gone_are_quoted_in_a_notice(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    t.update(cx, |view, w, cx| {
        let id = view.dictating().unwrap().id;
        view.finish_dictation(id, cx);
        view.open_thread(&t.ids[1], w, cx);
        view.engine.store().delete_thread(&t.ids[0]).unwrap();
    });
    cx.run_until_parked();
    assert!(t.notice(cx).contains("ship the fix"), "{}", t.notice(cx));
}

#[gpui_kit::test]
fn a_silent_or_unplugged_microphone_still_ends_the_recording(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.fake.0.lock().unwrap().silent = true;
    t.click(cx, "dictate");
    cx.executor().advance_clock(LIMIT + POLL);
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0, "ended by the clock");
    assert!(t.notice(cx).contains("No speech"), "{}", t.notice(cx));

    t.fake.0.lock().unwrap().silent = false;
    t.click(cx, "dictate");
    t.fake.0.lock().unwrap().unplug = true;
    cx.executor().advance_clock(POLL * 2);
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please ship the fix");
    assert!(
        t.notice(cx).contains("Recording stopped"),
        "{}",
        t.notice(cx)
    );
}

#[gpui_kit::test]
fn send_ends_a_recording_even_with_an_empty_composer(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.update(cx, |view, w, cx| {
        view.composer
            .update(cx, |input, cx| input.set_value("", w, cx));
        // Keeps the send from starting an agent.
        view.paste.attaching.insert(t.ids[0].clone(), 1);
    });
    t.click(cx, "dictate");
    t.click(cx, "send");
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "ship the fix");
}

#[gpui_kit::test]
fn a_recording_alone_is_a_message(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.update(cx, |view, w, cx| {
        view.composer
            .update(cx, |input, cx| input.set_value("", w, cx));
        view.start_dictation(None, false, w, cx);
    });
    cx.run_until_parked();
    t.update(cx, |view, _, _| {
        // A running turn: the message is queued, so no agent is started.
        view.settings.queue_follow_ups = true;
        view.open.as_mut().unwrap().running = Some("turn".into());
    });
    t.update(cx, |view, w, cx| view.submit(w, cx));
    cx.run_until_parked();
    let files = t.update(cx, |view, _, _| {
        let queued: Vec<_> = view.queue.drafts().map(|(_, d)| d.files.clone()).collect();
        assert_eq!(queued.len(), 1, "queued: {:?}", view.notice);
        queued[0].clone()
    });
    assert!(files[0].ends_with("recording.wav"));
    std::fs::remove_file(&files[0]).unwrap();
}

#[gpui_kit::test]
fn a_removed_recording_leaves_no_file(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let record = |cx: &mut TestAppContext| {
        t.update(cx, |view, w, cx| view.start_dictation(None, false, w, cx));
        cx.run_until_parked();
        t.step(cx, |_, _| {});
        t.click(cx, "dictation-stop");
        t.update(cx, |view, _, _| {
            PathBuf::from(view.attached_files[0].clone())
        })
    };
    let removed = record(cx);
    assert!(removed.exists());
    t.click(cx, "detach-0");
    assert!(!removed.exists(), "removed from the composer");

    let discarded = record(cx);
    t.update(cx, |view, w, cx| {
        view.open_thread(&t.ids[1], w, cx);
        view.discard_draft(&t.ids[0], w, cx);
    });
    assert!(discarded.exists(), "undo can still bring it back");
    t.update(cx, |view, w, cx| view.undo_last(w, cx));
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert!(discarded.exists(), "brought back");
    t.update(cx, |view, w, cx| view.discard_draft(&t.ids[0], w, cx));
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert!(!discarded.exists(), "the undo lapsed");
}

#[test]
fn a_discarded_permission_wait_opens_no_microphone() {
    let fake = Fake::default();
    let opened = open(&fake, Some(Destination::Mac), &[], &AtomicBool::new(true));
    assert!(matches!(opened, Opened::Failed(_)));
    assert!(fake.0.lock().unwrap().opened.is_empty());
}

/// A running turn with queueing on: what is sent can be read from the queue,
/// and no agent is started.
fn queueing(t: &Setup, cx: &mut TestAppContext) {
    t.update(cx, |view, _, _| {
        view.settings.queue_follow_ups = true;
        view.open.as_mut().unwrap().running = Some("turn".into());
    });
}

fn queued(t: &Setup, cx: &mut TestAppContext) -> Vec<String> {
    t.update(cx, |view, _, _| {
        view.queue.drafts().map(|(_, d)| d.text.clone()).collect()
    })
}

#[gpui_kit::test]
fn a_send_while_the_words_are_coming_waits_for_them(cx: &mut TestAppContext) {
    for (cleanup, raw, stop) in [false, true].into_iter().flat_map(|cleanup| {
        [
            (false, "send"),
            (false, "stop"),
            (true, "send"),
            (true, "stop"),
        ]
        .map(|(raw, stop)| (cleanup, raw, stop))
    }) {
        let t = setup(cx, Some(Destination::Mac));
        t.update(cx, |view, w, cx| {
            view.settings.voice.cleanup = cleanup;
            if raw {
                view.start_dictation(None, false, w, cx);
            } else {
                view.toggle_dictation(false, w, cx);
            }
        });
        cx.run_until_parked();
        queueing(&t, cx);
        // Nothing runs in between: the answer is not in at the second press.
        t.update(cx, |view, w, cx| {
            if stop == "send" {
                view.submit(w, cx);
            } else {
                let id = view.dictating().unwrap().id;
                view.finish_dictation(id, cx);
            }
            view.submit(w, cx);
            assert!(
                view.queue.drafts().next().is_none(),
                "{cleanup} {raw} {stop}"
            );
        });
        cx.run_until_parked();
        let sent = queued(&t, cx);
        assert_eq!(sent.len(), 1, "{cleanup} {raw} {stop}: {sent:?}");
        assert_eq!(sent[0], if raw { "Please" } else { "Please ship the fix" });
        let files = t.update(cx, |view, _, _| {
            view.queue.drafts().next().unwrap().1.files.clone()
        });
        assert_eq!(files.len(), usize::from(raw));
        for file in files {
            std::fs::remove_file(file).unwrap();
        }
    }
}

#[gpui_kit::test]
fn the_send_chord_and_steer_keep_their_kind(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    queueing(&t, cx);
    t.update(cx, |view, w, cx| {
        view.send_chord(w, cx);
        assert_eq!(
            view.dictating().unwrap().send.as_ref().unwrap().0,
            SendAs::Chord
        );
        view.steer(w, cx);
        assert_eq!(
            view.dictating().unwrap().send.as_ref().unwrap().0,
            SendAs::Steer
        );
    });
}

#[gpui_kit::test]
fn a_recording_alone_can_steer(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.update(cx, |view, w, cx| {
        view.composer
            .update(cx, |input, cx| input.set_value("", w, cx));
        view.start_dictation(None, false, w, cx);
    });
    cx.run_until_parked();
    t.step(cx, |_, _| {});
    t.click(cx, "dictation-stop");
    queueing(&t, cx);
    let file = t.update(cx, |view, w, cx| {
        view.steer(w, cx);
        let queued: Vec<_> = view.queue.drafts().map(|(_, d)| d.files.clone()).collect();
        assert_eq!(queued.len(), 1, "{:?}", view.notice);
        queued[0][0].clone()
    });
    std::fs::remove_file(file).unwrap();
}

#[gpui_kit::test]
fn what_is_still_being_heard_follows_the_draft_to_its_new_chat(cx: &mut TestAppContext) {
    for (raw, deferred) in [(false, false), (true, false), (false, true)] {
        let t = setup(cx, Some(Destination::Mac));
        t.update(cx, |view, w, cx| {
            if raw {
                view.start_dictation(None, false, w, cx);
            } else {
                view.toggle_dictation(false, w, cx);
            }
        });
        cx.run_until_parked();
        t.update(cx, |view, w, cx| {
            let id = view.dictating().unwrap().id;
            if deferred {
                view.deliver_dictation(id, Heard::Words("ship the fix".into()), cx);
            } else {
                view.finish_dictation(id, cx);
            }
            view.moving_draft = Some(t.ids[0].clone());
            view.open_thread(&t.ids[1], w, cx);
            view.land_moving_draft(w, cx);
        });
        cx.run_until_parked();
        assert_eq!(t.parked(cx, 0).0, "", "{raw} {deferred}");
        if raw {
            assert_eq!(t.draft(cx), "Please");
            let file = t.update(cx, |view, _, _| view.attached_files[0].clone());
            std::fs::remove_file(file).unwrap();
        } else {
            assert_eq!(t.draft(cx), "Please ship the fix", "{deferred}");
        }
    }
}

#[gpui_kit::test]
fn a_discarded_transcription_is_stopped(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    t.update(cx, |view, _, cx| {
        let id = view.dictating().unwrap().id;
        view.finish_dictation(id, cx);
        view.cancel_dictation(cx);
    });
    cx.run_until_parked();
    assert!(t.fake.0.lock().unwrap().cancelled);
    assert_eq!(t.draft(cx), "Please");
}

#[gpui_kit::test]
fn the_start_of_what_was_said_is_not_sent_by_itself(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.fake.0.lock().unwrap().stops_early = true;
    t.click(cx, "dictate");
    queueing(&t, cx);
    t.update(cx, |view, w, cx| view.submit(w, cx));
    cx.run_until_parked();
    assert!(queued(&t, cx).is_empty());
    assert_eq!(t.draft(cx), "Please ship the fix");
    assert!(t.notice(cx).contains("Not sent"), "{}", t.notice(cx));
}

#[gpui_kit::test]
fn a_prompt_of_the_apps_own_does_not_take_the_words(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    queueing(&t, cx);
    t.update(cx, |view, w, cx| {
        let id = view.dictating().unwrap().id;
        view.finish_dictation(id, cx);
        let comment = crate::review_comment::ReviewComment::on_file("a.txt", "x", 1, 1, "Why");
        view.review_comments
            .update(cx, |list, _| list.extend(comment));
        view.interaction_mode = InteractionMode::Plan;
        view.run_workflow_here("Do the thing".into(), w, cx);
        view.run_slash(SlashCommand::Tour, "", w, cx);
        view.approve_plan(w, cx);
        assert_eq!(view.interaction_mode, InteractionMode::Plan);
    });
    assert!(t.notice(cx).contains("dictation"), "{}", t.notice(cx));
    cx.run_until_parked();
    assert!(queued(&t, cx).is_empty());
    assert_eq!(t.draft(cx), "Please ship the fix");
    t.update(cx, |view, _, cx| {
        assert_eq!(view.review_comments.read(cx).len(), 1)
    });
}

#[gpui_kit::test]
fn the_draft_is_frozen_until_it_goes_out(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    queueing(&t, cx);
    t.update(cx, |view, w, cx| {
        view.composer.update(cx, |input, cx| input.focus(w, cx));
        view.submit(w, cx);
        assert!(view.dictation_sends());
    });
    cx.update_window(t.window, |_, w, app| {
        w.render_frame(app);
        w.input(" and the nex", app);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(queued(&t, cx), ["Please ship the fix"]);
    // With queueing off a turn that began meanwhile is told.
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    queueing(&t, cx);
    t.update(cx, |view, w, cx| {
        view.settings.queue_follow_ups = false;
        view.submit(w, cx);
    });
    cx.run_until_parked();
    assert_eq!(t.draft(cx), "Please ship the fix");
    assert!(t.notice(cx).contains("Not sent"), "{}", t.notice(cx));
}

#[gpui_kit::test]
fn a_draft_that_was_replaced_is_not_sent(cx: &mut TestAppContext) {
    type Act = fn(&mut Workspace, &ThreadId, &mut Window, &mut Context<Workspace>);
    let acts: [(Act, &str); 3] = [
        (|view, id, w, cx| view.discard_draft(id, w, cx), ""),
        (
            |view, _, w, cx| view.mention_file("src/a.rs", w, cx),
            "Please @src/a.rs ship the fix",
        ),
        (
            |view, _, w, cx| {
                let old = drafts::ComposerDraft {
                    text: "Queued".into(),
                    ..Default::default()
                };
                view.apply_composer_draft(old, false, w, cx);
            },
            "ship the fix Queued",
        ),
    ];
    for (act, left) in acts {
        let t = setup(cx, Some(Destination::Mac));
        t.click(cx, "dictate");
        queueing(&t, cx);
        t.update(cx, |view, w, cx| {
            view.submit(w, cx);
            act(view, &t.ids[0], w, cx);
        });
        cx.run_until_parked();
        assert!(queued(&t, cx).is_empty(), "{left}");
        assert_eq!(t.draft(cx), left);
        assert_eq!(t.open_microphones(), 0);
        assert_eq!(t.notice(cx).contains("Not sent"), !left.is_empty());
    }
}

#[gpui_kit::test]
fn settings_do_not_move_where_the_words_land(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    t.update(cx, |view, w, cx| {
        view.composer.update(cx, |input, cx| {
            input.set_value("alpha OMEGA", w, cx);
            input.set_cursor_position(gpui_kit::component::input::Position::new(0, 6), w, cx);
        });
        view.open_settings(w, cx);
    });
    cx.executor().advance_clock(POLL * 2);
    cx.run_until_parked();
    assert_eq!(t.draft(cx), "alpha ship the fix OMEGA");
}

#[gpui_kit::test]
fn a_microphone_granted_with_settings_open_is_not_kept(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.update(cx, |view, w, cx| {
        view.toggle_dictation(false, w, cx);
        view.open_settings(w, cx);
    });
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.fake.0.lock().unwrap().recognized, 0);
    cx.update(|app| assert!(t.owner.read(app).dictation.sessions.is_empty()));
}

#[gpui_kit::test]
fn skip_during_cleanup_writes_the_words_as_heard(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    t.step(cx, |_, app| {
        t.owner.update(app, |view, cx| {
            let id = view.dictating().unwrap().id;
            view.session(id).unwrap().phase = Phase::Cleaning("raw words".into());
            cx.notify();
        });
    });
    t.click(cx, "dictation-skip");
    assert_eq!(t.draft(cx), "Please raw words");
    assert_eq!(t.open_microphones(), 0);
}
