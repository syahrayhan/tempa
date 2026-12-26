use std::path::Path;

use super::cloud::Request;
use super::*;

struct FakeHost(&'static str);

impl VoiceHost for FakeHost {
    fn microphone_access(&self) -> Access {
        Access::Granted
    }
    fn speech_access(&self) -> Access {
        Access::Granted
    }
    fn microphones(&self) -> Vec<Microphone> {
        Vec::new()
    }
    fn open(&self, _: Option<&str>) -> std::result::Result<Box<dyn Capture>, String> {
        Err("no microphone in tests".into())
    }
    fn recognize(
        &self,
        _: &[i16],
        _: &str,
        _: &[String],
    ) -> std::result::Result<(String, Option<String>), String> {
        // "a|why": the text, and why recognition stopped early.
        let (text, early) = self
            .0
            .split_once('|')
            .map_or((self.0, None), |(t, e)| (t, Some(e)));
        Ok((text.to_owned(), early.map(str::to_owned)))
    }
}

fn engine() -> (tempfile::TempDir, Engine) {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(dir.path()).unwrap();
    (dir, engine)
}

fn word(term: &str, aliases: &[&str]) -> CustomWord {
    CustomWord {
        term: term.into(),
        aliases: aliases.iter().map(|a| (*a).to_owned()).collect(),
    }
}

#[test]
fn nothing_is_chosen_for_the_user() {
    let (_dir, engine) = engine();
    assert_eq!(engine.settings().unwrap().voice.destination, None);
    let error = engine
        .transcribe(&FakeHost("hi"), &[1000; 16_000], None)
        .unwrap_err();
    assert!(error.to_string().contains("Settings → Voice"), "{error}");
}

#[test]
fn a_hold_ends_on_release_and_a_tap_does_not() {
    let (tap, hold) = (Duration::from_millis(120), Duration::from_millis(400));
    assert!(!ShortcutMode::Auto.release_stops(tap));
    assert!(ShortcutMode::Auto.release_stops(hold));
    assert!(ShortcutMode::Hold.release_stops(tap));
    assert!(!ShortcutMode::Toggle.release_stops(hold));
}

#[test]
fn the_first_connected_microphone_of_the_list_wins() {
    let mic = |id: &str| Microphone {
        id: id.into(),
        label: id.into(),
    };
    let order = [mic("usb"), mic("built-in")];
    assert_eq!(
        pick_microphone(&order, &[mic("built-in"), mic("usb")]),
        Some("usb")
    );
    assert_eq!(
        pick_microphone(&order, &[mic("built-in")]),
        Some("built-in")
    );
    assert_eq!(pick_microphone(&order, &[mic("other")]), None);
}

#[test]
fn hesitations_go_with_their_commas_and_words_stay() {
    for (heard, language, want) in [
        ("Uh, so we ship it.", "", "So we ship it."),
        ("I, um, think so", "en", "I, think so"),
        (
            "um is kept without a language",
            "",
            "um is kept without a language",
        ),
        ("We are done, uh.", "", "We are done."),
        ("Hmm. Fix hmm.ai and uh-oh", "", "Fix hmm.ai and uh-oh"),
        ("ship   it\nnow", "", "ship   it\nnow"),
        ("uh", "", ""),
    ] {
        assert_eq!(remove_fillers(heard, language, ""), want, "{heard}");
    }
    assert_eq!(remove_fillers("uh no", "", "uh no"), "uh no");
}

#[test]
fn the_dictionary_spells_whole_words_and_the_project_wins() {
    let personal = [
        word("Perihelion", &["peri helion"]),
        word("GPUI", &["gooey"]),
    ];
    let project = [word("Gooey", &["gooey"])];
    assert_eq!(
        apply_words("peri helion uses gooey, not gooeyness", &personal),
        "Perihelion uses GPUI, not gooeyness"
    );
    let merged = merge_words(&project, &personal);
    assert_eq!(apply_words("gooey", &merged), "Gooey");
    assert_eq!(merged.len(), 2);
    let many: Vec<_> = (0..150).map(|n| word(&format!("w{n}"), &[])).collect();
    assert_eq!(merge_words(&many, &personal).len(), MAX_WORDS);
}

#[test]
fn dictated_text_is_spaced_into_the_draft() {
    assert_eq!(spaced("Fix", "the bug", ""), " the bug");
    assert_eq!(spaced("Fix ", "the bug", "now"), "the bug ");
    assert_eq!(spaced("(", "soon", ")"), "soon");
    assert_eq!(spaced("", "Hello.", ""), "Hello.");
}

#[test]
fn silence_is_cut_and_a_wav_says_what_it_holds() {
    assert!(speech_only(&[0; 32_000]).is_empty());
    let mut heard = vec![0; 32_000];
    heard.extend([3000; 16_000]);
    heard.extend([0; 32_000]);
    let kept = speech_only(&heard).len();
    assert!((16_000..30_000).contains(&kept), "{kept}");
    let file = wav(&[1, -1]);
    assert_eq!(file.len(), 48);
    assert_eq!(&file[..4], b"RIFF");
    assert_eq!(&file[24..28], &16_000u32.to_le_bytes());
}

#[test]
fn a_key_goes_to_the_secret_store_and_only_to_its_own_address() {
    let (_dir, engine) = engine();
    assert!(
        engine
            .set_speech_service(CloudKind::OpenAi, "", "", "")
            .is_err()
    );
    assert!(
        engine
            .set_speech_service(CloudKind::Custom, "http://localhost:8000/v1", "", "k")
            .is_err()
    );
    engine
        .set_speech_service(CloudKind::Custom, "https://a.example/v1", "", "sk-one")
        .unwrap();
    let saved = engine.settings().unwrap().voice;
    let service = saved.service(CloudKind::Custom).unwrap();
    assert_eq!(service.model, "whisper-1");
    assert!(service.key[0].value.is_empty() && service.key[0].sensitive);
    assert!(!serde_json::to_string(&saved).unwrap().contains("sk-one"));
    assert_eq!(engine.fake_secret_count(), 1);
    // A blank key keeps the saved one for the same address only.
    engine
        .set_speech_service(CloudKind::Custom, "https://a.example/v1", "large", "")
        .unwrap();
    assert_eq!(engine.fake_secret_count(), 1);
    engine
        .set_speech_service(CloudKind::Custom, "https://b.example/v1", "large", "")
        .unwrap();
    assert_eq!(engine.fake_secret_count(), 0);
    engine
        .update_settings(|s| {
            s.voice.destination = Some(Destination::Cloud(CloudKind::Custom));
        })
        .unwrap();
    engine.remove_speech_service(CloudKind::Custom).unwrap();
    assert_eq!(engine.settings().unwrap().voice.destination, None);
}

fn request(kind: CloudKind, translate: bool, terms: &[String]) -> Request<'_> {
    Request {
        kind,
        base_url: kind.base_url(),
        model: kind.default_model(),
        key: "sk-secret",
        language: "de",
        translate,
        keep_fillers: false,
        silence_filtering: true,
        terms,
    }
}

#[test]
fn each_service_gets_its_own_fields() {
    let terms = vec!["GPUI".to_owned()];
    let text = |kind, translate| {
        let (url, content, body) = request(kind, translate, &terms).parts(b"RIFF");
        (url, content, String::from_utf8(body).unwrap())
    };
    let (url, content, body) = text(CloudKind::OpenAi, false);
    assert_eq!(url, "https://api.openai.com/v1/audio/transcriptions");
    assert!(content.starts_with("multipart/form-data; boundary="));
    for part in ["gpt-transcribe", "languages[]", "keywords[]", "audio.wav"] {
        assert!(body.contains(part), "{part}");
    }
    let (url, _, body) = text(CloudKind::OpenAi, true);
    assert_eq!(url, "https://api.openai.com/v1/audio/translations");
    assert!(body.contains("whisper-1") && !body.contains("languages[]"));
    let (url, _, body) = text(CloudKind::ElevenLabs, false);
    assert_eq!(url, "https://api.elevenlabs.io/v1/speech-to-text");
    for part in ["model_id", "language_code", "keyterms", "tag_audio_events"] {
        assert!(body.contains(part), "{part}");
    }
    let (url, _, body) = text(CloudKind::Xai, false);
    assert_eq!(url, "https://api.x.ai/v1/stt");
    for part in ["grok-voice-transcribe-2.0", "keyterm", "name=\"format\""] {
        assert!(body.contains(part), "{part}");
    }
    assert!(body.contains("name=\"filler_words\"\r\n\r\nfalse"));
    assert!(!body.contains("vad_threshold"));
    // Nothing follows the file: Grok would not read it.
    assert!(body.rfind("filename=\"audio.wav\"") > body.rfind("name=\"filler_words\""));
    let mut keeping = request(CloudKind::Xai, false, &terms);
    (keeping.keep_fillers, keeping.silence_filtering) = (true, false);
    let body = String::from_utf8(keeping.parts(b"RIFF").2).unwrap();
    assert!(body.contains("name=\"filler_words\"\r\n\r\ntrue"));
    assert!(body.contains("name=\"vad_threshold\"\r\n\r\n0"));
    let (url, content, body) = text(CloudKind::OpenRouter, false);
    assert_eq!(url, "https://openrouter.ai/api/v1/audio/transcriptions");
    assert_eq!(content, "application/json");
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["provider"]["zdr"], true);
    assert_eq!(body["input_audio"]["data"], base64_encode(b"RIFF"));
}

#[test]
fn the_key_is_never_on_the_command_line_or_in_an_error() {
    for kind in CloudKind::ALL {
        let request = request(kind, false, &[]);
        let (command, config) =
            request.command("https://x.example", "audio/wav", Path::new("/tmp/body"));
        let line: Vec<_> = command.get_args().map(|a| a.to_string_lossy()).collect();
        assert!(!line.join(" ").contains("sk-secret"));
        assert!(line.contains(&"=https".into()));
        // curl before 8.3 has neither option; the key goes in on stdin.
        assert!(
            !line
                .iter()
                .any(|a| a == "--variable" || a == "--expand-header")
        );
        assert!(config.contains("sk-secret"), "{config}");
        assert!(command.get_envs().next().is_none());
        let error = request
            .read("{\"error\":{\"message\":\"bad key sk-secret\"}}\n401")
            .unwrap_err();
        assert!(!error.contains("sk-secret"), "{error}");
        assert_eq!(request.read("{\"text\":\"hi\"}\n200").unwrap(), "hi");
    }
}

#[test]
fn what_was_heard_is_filtered_and_spelled_for_its_project() {
    let (_dir, engine) = engine();
    engine
        .update_settings(|s| {
            s.voice.destination = Some(Destination::Mac);
            s.voice.words = vec![word("GPUI", &["gooey"])];
        })
        .unwrap();
    let host = FakeHost("uh gooey");
    // Apple Speech: no filler removal, and the dictionary only with cleanup.
    assert_eq!(
        engine.transcribe(&host, &[0; 10], None).unwrap().0,
        "uh gooey"
    );
    engine.update_settings(|s| s.voice.cleanup = true).unwrap();
    assert_eq!(
        engine.transcribe(&host, &[0; 10], None).unwrap().0,
        "uh GPUI"
    );
}

#[test]
fn cleanup_is_skipped_when_off_or_nothing_writes_text() {
    let (_dir, engine) = engine();
    let draft = DraftAround::default();
    let clean = |e: &Engine| e.clean_up_transcript(None, None, "hello", &draft).unwrap();
    assert_eq!(clean(&engine), None);
    engine.update_settings(|s| s.voice.cleanup = true).unwrap();
    assert_eq!(clean(&engine), None);
}

#[test]
fn the_cleanup_prompt_carries_the_draft_and_the_cue() {
    let voice = VoiceSettings {
        correction_cue: "scratch that".into(),
        ..VoiceSettings::default()
    };
    let draft = DraftAround {
        before: "Rename the ".into(),
        selected: "old".into(),
        after: " file".into(),
    };
    let prompt = cleanup_prompt(&voice, "new one", &draft);
    for part in [
        "<transcript>\nnew one\n</transcript>",
        "<composer_selection>\nold\n",
        "\"scratch that\"",
        "`transcription`",
    ] {
        assert!(prompt.contains(part), "{part}");
    }
}

#[test]
fn a_reply_is_read_without_its_markup_and_code() {
    let reply = "# Done\n\nRun `cargo test` in [the root](/r).\n\n```sh\nrm -rf x\n```\n\n- one\n- **two**\n";
    assert_eq!(
        speakable(reply, false),
        "Done\nRun cargo test in the root.\none\ntwo"
    );
    assert!(speakable(reply, true).contains("rm -rf x"));
}

#[test]
fn a_hostile_reply_is_read_without_overflowing_a_small_stack() {
    // macOS gives a dispatch queue's thread 512 KiB.
    let thread = std::thread::Builder::new().stack_size(512 * 1024);
    let read = thread.spawn(|| {
        for marker in [">", "- ", "* a ", "_a ", "[", "<a>", "~~a "] {
            for n in [999, 40_000] {
                let reply = format!("{}end", marker.repeat(n));
                assert!(speakable(&reply, false).contains("end"), "{marker} {n}");
            }
        }
        assert_eq!(speakable(&"> ".repeat(40_000), false), "");
    });
    read.unwrap().join().unwrap();
}

#[test]
fn a_recognition_that_stopped_early_keeps_its_text_and_says_why() {
    let (_dir, engine) = engine();
    engine
        .update_settings(|s| s.voice.destination = Some(Destination::Mac))
        .unwrap();
    let heard = engine
        .transcribe(&FakeHost("the start|lost the recogniser"), &[0; 10], None)
        .unwrap();
    assert_eq!(
        heard,
        ("the start".into(), Some("lost the recogniser".into()))
    );
}

#[test]
fn a_long_reply_is_not_parsed() {
    let long = "**bold** word. ".repeat(4_000);
    let reply = format!("{long}\n\n```\nrm -rf x\n```\n\n[end](http://u)");
    let read = speakable(&reply, false);
    // Parsed, a link would lose its address.
    assert!(
        read.ends_with("end(http://u)"),
        "{}",
        &read[read.len() - 40..]
    );
    assert!(!read.contains("rm -rf") && !read.contains('*'));
    assert!(speakable(&reply, true).contains("rm -rf x"));
}

#[test]
fn other_marks_inside_a_fence_do_not_end_it() {
    let filler = "word ".repeat(10_000);
    let reply =
        format!("```x``` before\n````sh\n~~~\nrm -rf x\n```\nrm -rf y\n````\nAfter {filler}");
    let read = speakable(&reply, false);
    assert!(!read.contains("rm -rf"), "{}", &read[..80]);
    assert!(read.starts_with("x before") && read.contains("After"));
}

#[test]
fn the_screen_s_words_find_their_place_in_what_is_read() {
    let text = "Ship the fix.\nThen rest, and ship the docs.";
    let from = |passage, word| spoken_offset(text, passage, word).map(|at| &text[at..]);
    assert_eq!(from("ship the docs.", None), Some("ship the docs."));
    assert_eq!(
        from("Then rest, and ship the docs.", Some("ship")),
        Some("ship the docs.")
    );
    assert_eq!(
        from("Ship the fix.", Some("fix")),
        Some("fix.\nThen rest, and ship the docs.")
    );
    assert_eq!(from("nothing here", None), None);
    assert_eq!(from("Ship the fix.", Some("absent")), Some(text));
    // Code that is not read, though the prose has a word of it.
    assert_eq!(from("ship --all --now", Some("ship")), None);
    assert_eq!(from("ship --all --now", None), None);
    // A selection that starts or ends inside a word.
    let rest = Some("rest, and ship the docs.");
    for cut in ["est, and ship", "rest, an", "est, a", "es"] {
        assert_eq!(from(cut, None), rest, "{cut}");
    }
    // Whole words win from an earlier word that only has them in it.
    let text = "The report says this port is 80. She said no. Then he said yes, it calls a helper.";
    let from = |passage| spoken_offset(text, passage, None).map(|at| &text[at..]);
    for whole in ["port", "is", "he said", "he said yes"] {
        let at = text
            .find(&format!(" {whole} "))
            .or(text.find(&format!(" {whole},")));
        assert_eq!(from(whole), at.map(|at| &text[at + 1..]), "{whole}");
    }
    // Code that is not read, though the prose has its letters.
    assert_eq!(from("ls -a"), None);
    assert_eq!(from("-epor"), None);
}
