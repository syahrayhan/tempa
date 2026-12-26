//! Nothing here reaches a service: requests go to a stand-in, or are cancelled before `curl`
//! starts.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};

use super::*;
use crate::voice::{VoiceSettings, base64_encode};

fn engine() -> (tempfile::TempDir, Engine) {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(dir.path()).unwrap();
    (dir, engine)
}

fn keyed(kind: CloudKind) -> (tempfile::TempDir, Engine) {
    let (dir, engine) = engine();
    engine
        .set_speech_service(kind, "", "", "sk-secret")
        .unwrap();
    (dir, engine)
}

fn ok(content_type: &str, body: impl Into<Vec<u8>>) -> Result<SpeechReply, String> {
    Ok(SpeechReply {
        status: 200,
        content_type: content_type.to_owned(),
        body: body.into(),
    })
}

fn voice(kind: CloudKind, model: &str, voice: &str, language: &str) -> Voice {
    Voice {
        kind,
        model: model.into(),
        voice: voice.into(),
        language: language.into(),
    }
}

#[test]
fn each_service_is_asked_as_t3_asks_it() {
    let (url, body) = speech_request(&voice(CloudKind::Xai, "grok-tts", "eve", ""), 125, "Hi");
    assert_eq!(url, "https://api.x.ai/v1/tts");
    assert_eq!(
        body,
        json!({"text": "Hi", "voice_id": "eve", "language": "auto", "speed": 1.25,
               "output_format": {"codec": "pcm", "sample_rate": 24000}})
    );
    let french = voice(CloudKind::Xai, "grok-tts", "eve", "fr");
    assert_eq!(speech_request(&french, 100, "Hi").1["language"], "fr");
    let (url, body) = speech_request(
        &voice(CloudKind::OpenRouter, "m/t", "nova", "fr"),
        150,
        "Hi",
    );
    assert_eq!(url, "https://openrouter.ai/api/v1/audio/speech");
    assert_eq!(
        body,
        json!({"input": "Hi", "model": "m/t", "voice": "nova", "response_format": "pcm"})
    );
    let silent = voice(CloudKind::OpenRouter, "m/t", "", "");
    assert!(speech_request(&silent, 100, "Hi").1.get("voice").is_none());
    // A voice typed by hand can't change the address.
    let eleven = voice(CloudKind::ElevenLabs, "eleven_v3", "a/../b?c", "");
    let (url, body) = speech_request(&eleven, 150, "Hi");
    assert_eq!(
        url,
        "https://api.elevenlabs.io/v1/text-to-speech/a%2F%2E%2E%2Fb%3Fc/stream/with-timestamps?output_format=mp3_44100_64"
    );
    assert_eq!(body, json!({"text": "Hi", "model_id": "eleven_v3"}));
}

#[test]
fn the_key_is_only_on_standard_input_and_no_redirect_is_followed() {
    for (kind, header) in [
        (CloudKind::Xai, "Authorization: Bearer sk-secret"),
        (CloudKind::ElevenLabs, "xi-api-key: sk-secret"),
    ] {
        let request = SpeechRequest::new(
            kind,
            "https://example.test/x".into(),
            "sk-secret".into(),
            Some(json!({"text": "private"})),
        );
        let (command, config) = request.command(Some(Path::new("/tmp/b.json")));
        let args: Vec<String> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.iter()
                .all(|a| !a.contains("sk-secret") && !a.contains("private"))
        );
        assert!(args.iter().all(|a| a != "-L" && a != "--location"));
        assert!(args.windows(2).any(|w| w == ["--proto", "=https"]));
        assert!(args.windows(2).any(|w| w == ["--max-time", "120"]));
        assert!(config.contains(header), "{config}");
        assert!(
            config.contains("data-binary = \"@/tmp/b.json\""),
            "{config}"
        );
    }
}

#[test]
fn a_stopped_request_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let request = SpeechRequest::new(
        CloudKind::Xai,
        "https://api.x.ai/v1/tts".into(),
        "sk-secret".into(),
        Some(json!({"text": "Hi"})),
    );
    let stopped = Arc::new(AtomicBool::new(true));
    let sent = perihelion_git::cancellable(stopped, || request.send(dir.path()));
    assert_eq!(sent.err().as_deref(), Some("Cancelled."));
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "the body was removed"
    );
}

#[test]
fn the_reply_is_split_from_its_status_and_type() {
    let parsed = reply(b"ID3\n\0audio\n\naudio/mpeg\n200".to_vec()).unwrap();
    assert_eq!(
        (parsed.status, parsed.content_type.as_str()),
        (200, "audio/mpeg")
    );
    assert_eq!(parsed.body, b"ID3\n\0audio\n");
    assert!(reply(b"nothing".to_vec()).is_none());
}

#[test]
fn a_missing_or_refused_key_and_a_used_up_plan_say_so() {
    let (_dir, none) = engine();
    let asked = voice(CloudKind::Xai, "grok-tts", "eve", "");
    let never: &Sender = &|_| panic!("nothing is sent without a key");
    assert_eq!(
        none.speech(&asked, 100, "Hi", never).unwrap_err(),
        "Add your Grok TTS API key in Settings → Voice."
    );
    let (_dir, engine) = keyed(CloudKind::Xai);
    for (status, message) in [
        (
            401,
            "Grok TTS rejected the API key. Check its permissions and billing.",
        ),
        (
            403,
            "Grok TTS rejected the API key. Check its permissions and billing.",
        ),
        (429, "Grok TTS reached a usage limit. Try again later."),
        (500, "Grok TTS could not generate speech. Try again later."),
        (302, "Grok TTS could not generate speech. Try again later."),
    ] {
        let send: &Sender = &move |_| {
            Ok(SpeechReply {
                status,
                content_type: String::new(),
                body: b"sk-secret".to_vec(),
            })
        };
        assert_eq!(engine.speech(&asked, 100, "Hi", send).unwrap_err(), message);
    }
    let empty: &Sender = &|_| ok("audio/pcm", Vec::new());
    assert!(engine.speech(&asked, 100, "Hi", empty).is_err());
}

#[test]
fn pcm_becomes_wav_at_the_speed_asked() {
    let (_dir, engine) = keyed(CloudKind::Xai);
    let send: &Sender = &|request| {
        assert_eq!(request.key, "sk-secret");
        ok("audio/pcm", [1u8, 2, 3, 4, 5])
    };
    let asked = voice(CloudKind::Xai, "grok-tts", "eve", "");
    let speech = engine.speech(&asked, 150, "Hi", send).unwrap();
    assert_eq!(speech.speed, 150);
    assert!(speech.words.is_empty());
    assert_eq!(&speech.audio[..4], b"RIFF");
    assert_eq!(&speech.audio[24..28], 24_000u32.to_le_bytes());
    assert_eq!(&speech.audio[44..], [1, 2, 3, 4]);

    let router = |content_type: &str| {
        audio_speech(SpeechReply {
            status: 200,
            content_type: content_type.into(),
            body: vec![0; 8],
        })
        .unwrap()
    };
    let raw = router("audio/L16; rate=8000; channels=2");
    assert_eq!(&raw.audio[22..28], [2, 0, 0x40, 0x1f, 0, 0]);
    assert_eq!(router("audio/mpeg").audio, vec![0; 8], "played as it is");
}

#[test]
fn elevenlabs_times_the_words_it_speaks() {
    let text = "Hi 🙂 there.";
    let line = |audio: &[u8], characters: &[&str], from: &[f64], to: &[f64]| {
        json!({"audio_base64": base64_encode(audio), "alignment": {
            "characters": characters,
            "character_start_times_seconds": from,
            "character_end_times_seconds": to,
        }})
        .to_string()
    };
    let body = [
        line(
            b"one",
            &["H", "i", " ", "🙂"],
            &[0., 0.1, 0.2, 0.3],
            &[0.1, 0.2, 0.3, 0.3],
        ),
        line(
            b"two",
            &[" ", "t", "h", "e", "r", "e", "."],
            &[0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9],
            &[0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0],
        ),
    ]
    .join("\n");
    let speech = timed_speech(text, body.as_bytes()).unwrap();
    assert_eq!(speech.audio, b"onetwo");
    let heard: Vec<(&str, f64, f64)> = speech
        .words
        .iter()
        .map(|w| (&text[w.start..w.end], w.from, w.to))
        .collect();
    // An emoji is not spoken.
    assert_eq!(heard, [("Hi", 0., 0.2), ("there.", 0.4, 1.0)]);
    // Once the characters stop matching, no more words come.
    let other = line(b"x", &["H", "i", " ", "N", "o"], &[0.; 5], &[1.; 5]);
    let words = timed_speech(text, other.as_bytes()).unwrap().words;
    assert_eq!(words.len(), 1);
    assert!(timed_speech(text, b"not json").is_none());
}

#[test]
fn words_are_estimated_by_length_with_pauses() {
    let words = estimated_words("Hi, all. Go", 20.);
    let heard: Vec<(usize, usize)> = words.iter().map(|w| (w.start, w.end)).collect();
    assert_eq!(heard, [(0, 3), (4, 8), (9, 11)]);
    // Weights 6, 9 and 3 of 18.
    assert!((words[1].from - 20. * 6. / 18.).abs() < 1e-9);
    assert!((words[2].to - 20.).abs() < 1e-9);
    assert_eq!(word_at(&words, -1.), None);
    assert_eq!(word_at(&words, words[1].from - 0.05), Some(&words[1]));
    assert_eq!(word_at(&words, 99.), Some(&words[2]));
    assert!(estimated_words("", 5.).is_empty());
}

#[test]
fn long_text_is_cut_at_sentences_in_order() {
    assert_eq!(speech_pieces("  One. Two.  "), [(2, "One. Two.")]);
    assert!(speech_pieces(" \n ").is_empty());
    let first = format!("{}.", "a".repeat(600));
    let text = format!("{first} {first}\n{}", "b".repeat(1500));
    let pieces = speech_pieces(&text);
    for (at, piece) in &pieces {
        assert!(units(piece) <= PIECE_LIMIT);
        assert_eq!(&text[*at..*at + piece.len()], *piece);
    }
    assert_eq!(pieces[0], (0, first.as_str()));
    assert_eq!(pieces[1].0, first.len() + 1);
    assert_eq!(pieces.len(), 4, "the run of b is split at the limit");
    let words = "word ".repeat(400);
    assert!(speech_pieces(&words)[0].1.ends_with("word"));
    // Wide characters need no space after their mark, and are not split.
    let cjk = "字。".repeat(700);
    let pieces = speech_pieces(&cjk);
    assert_eq!(units(pieces[0].1), PIECE_LIMIT);
    assert_eq!(pieces.iter().map(|p| p.1).collect::<String>(), cjk);
    assert_eq!(speech_pieces(&"🙂".repeat(600))[0].1.chars().count(), 500);
}

#[test]
fn speech_from_a_word_starts_at_its_sentence() {
    let text = "One. Two three.\nFour five";
    assert_eq!(sentence_start(text, 0), 0);
    assert_eq!(sentence_start(text, text.find("three").unwrap()), 5);
    assert_eq!(sentence_start(text, text.find("five").unwrap()), 16);
    let long = format!("{} end", "a".repeat(500));
    assert_eq!(sentence_start(&long, 501), 501);
    assert_eq!(sentence_start("v1.2 is out", 5), 0);
}

#[test]
fn catalogs_and_default_voices_come_from_each_service() {
    let (_dir, engine) = keyed(CloudKind::ElevenLabs);
    let send: &Sender = &|request| {
        assert!(request.body.is_none());
        let reply = if request.url.ends_with("/v1/models") {
            json!([{"model_id": "stt", "can_do_text_to_speech": false}, {"model_id": "v2", "name": "V2"}])
        } else {
            json!({"voices": [{"voice_id": "id1", "name": "George"}]})
        };
        ok("application/json", reply.to_string())
    };
    let catalog = engine.speech_catalog(CloudKind::ElevenLabs, send).unwrap();
    assert_eq!(catalog.default_model, "eleven_multilingual_v2");
    assert_eq!(catalog.models.len(), 1);
    assert_eq!(catalog.models[0].voices, [("id1".into(), "George".into())]);
    let never: &Sender = &|_| panic!("its defaults need no list");
    let chosen = engine
        .speech_voice(CloudKind::ElevenLabs, &VoiceSettings::default(), never)
        .unwrap();
    assert_eq!(
        (chosen.model.as_str(), chosen.voice.as_str()),
        (ELEVENLABS_MODEL, ELEVENLABS_VOICE)
    );
    let grok = engine
        .speech_voice(CloudKind::Xai, &VoiceSettings::default(), never)
        .unwrap();
    assert_eq!(
        (grok.model.as_str(), grok.voice.as_str()),
        ("grok-tts", "eve")
    );

    let broken: &Sender = &|_| ok("application/json", "{}");
    assert!(
        engine
            .speech_catalog(CloudKind::OpenRouter, broken)
            .is_err()
    );
    // OpenRouter's list is public, and its default model and that model's first voice come
    // from it. A failure above is not kept.
    let asked = RefCell::new(Vec::new());
    let send = |request: &SpeechRequest| {
        assert!(request.key.is_empty());
        asked.borrow_mut().push(request.url.clone());
        let reply: Value = json!({"data": [
            {"id": "a/b", "name": "B", "supported_voices": null},
            {"id": OPENROUTER_MODEL, "supported_voices": ["ann", "bo"]},
        ]});
        ok("application/json", reply.to_string())
    };
    let chosen = engine
        .speech_voice(CloudKind::OpenRouter, &VoiceSettings::default(), &send)
        .unwrap();
    assert_eq!(
        (chosen.model.as_str(), chosen.voice.as_str()),
        (OPENROUTER_MODEL, "ann")
    );
    // The list is kept, so the next reading and word click ask for nothing.
    engine
        .speech_voice(CloudKind::OpenRouter, &VoiceSettings::default(), &send)
        .unwrap();
    assert_eq!(asked.borrow().len(), 1);
}

#[test]
fn a_cloud_voice_reads_only_when_chosen_and_the_policy_has_no_say() {
    let (dir, engine) = engine();
    let chosen = engine
        .update_settings(|s| {
            s.voice.read_cloud = Some(CloudKind::Xai);
        })
        .unwrap();
    assert_eq!(engine.read_cloud(&chosen.voice), None, "read aloud is off");
    let on = engine
        .update_settings(|s| s.voice.read_aloud = true)
        .unwrap();
    assert_eq!(engine.read_cloud(&on.voice), Some(CloudKind::Xai));
    let other = VoiceSettings {
        read_cloud: Some(CloudKind::OpenAi),
        ..on.voice.clone()
    };
    assert_eq!(engine.read_cloud(&other), None, "it has no voices here");

    let policy = dir.path().join("policy.json");
    std::fs::write(
        &policy,
        r#"{"schemaVersion":1,"organization":"Acme","settings":{"voice.read_aloud":{"value":true,"locked":true}}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        std::fs::set_permissions(&policy, std::fs::Permissions::from_mode(0o644)).unwrap();
        let owner = std::fs::metadata(&policy).unwrap().uid();
        engine.load_managed_policy(&policy, owner).unwrap();
        let shown = engine.settings().unwrap().voice;
        assert!(shown.read_aloud);
        assert_eq!(engine.read_cloud(&shown), None, "fixed to this computer");
    }
}

#[test]
fn a_spoken_word_starts_after_a_space_or_a_wide_sentence_end() {
    let text = "第一句话。第二句话。 ok v1.2 end";
    let second = text.find("第二").unwrap();
    assert_eq!(spoken_word_start(text, second + 3), second);
    assert_eq!(spoken_word_start(text, 3), 0);
    let version = text.find("v1").unwrap();
    assert_eq!(spoken_word_start(text, version + 3), version);
}
