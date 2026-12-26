use super::*;
use std::{fs, io::Write};

pub(super) fn sample_pdf() -> Vec<u8> {
    let mut v = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in [
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 24 24] /Contents 5 0 R >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 36 24] /Contents 6 0 R >>".into(),
        "1 0 0 rg 0 0 12 12 re f".to_string(),
        "0 0 1 rg 0 0 12 12 re f".to_string(),
    ]
    .iter()
    .enumerate()
    {
        offsets.push(v.len());
        writeln!(v, "{} 0 obj", i + 1).unwrap();
        if i >= 4 {
            writeln!(
                v,
                "<< /Length {} >>\nstream\n{object}\nendstream",
                object.len()
            )
            .unwrap();
        } else {
            writeln!(v, "{object}").unwrap();
        }
        writeln!(v, "endobj").unwrap();
    }
    let xref = v.len();
    writeln!(v, "xref\n0 7\n0000000000 65535 f ").unwrap();
    for o in offsets {
        writeln!(v, "{o:010} 00000 n ").unwrap();
    }
    writeln!(
        v,
        "trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
    )
    .unwrap();
    v
}

/// A PDF with one line of Helvetica per page.
pub(super) fn text_pdf(lines: &[&str]) -> Vec<u8> {
    let n = lines.len();
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    for (i, line) in lines.iter().enumerate() {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            5 + 2 * i
        ));
        let stream = format!("BT /F1 12 Tf 10 50 Td ({line}) Tj ET");
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
    }
    let mut v = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(v.len());
        writeln!(v, "{} 0 obj\n{object}\nendobj", i + 1).unwrap();
    }
    let xref = v.len();
    let size = objects.len() + 1;
    writeln!(v, "xref\n0 {size}\n0000000000 65535 f ").unwrap();
    for offset in offsets {
        writeln!(v, "{offset:010} 00000 n ").unwrap();
    }
    writeln!(
        v,
        "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
    )
    .unwrap();
    v
}

#[test]
fn a_pdf_gives_its_text_and_paints_its_marks() {
    let doc = Arc::new(text_pdf(&["a needle here", "hay"]));
    let pages = mac::text(&doc, &Password::default()).unwrap();
    assert_eq!(pages, ["a needle here", "hay"]);
    let image = |marks: &[usize]| match mac::page(doc.clone(), 1, &Password::default(), marks) {
        Ok(Content::Pdf { image, .. }) => image.bytes.clone(),
        other => panic!("{other:?}"),
    };
    assert_ne!(image(&[]), image(&[2, 6]));
    // A range past the text paints nothing.
    assert_eq!(image(&[]), image(&[90, 4]));
    let locked = Arc::new(include_bytes!("tests/fixtures/locked.pdf").to_vec());
    assert!(mac::text(&locked, &Password::default()).is_err());
}

#[test]
fn page_renders_distinct_rasters_and_invalid_pages_fail() {
    let doc = Arc::new(sample_pdf());
    let Content::Pdf {
        index: 1,
        count: 2,
        image: a,
        ..
    } = mac::page(doc.clone(), 1, &Password::default(), &[]).unwrap()
    else {
        panic!("not first page")
    };
    let Content::Pdf {
        index: 2,
        count: 2,
        image: b,
        ..
    } = mac::page(doc.clone(), 2, &Password::default(), &[]).unwrap()
    else {
        panic!("not second page")
    };
    assert_ne!(a.bytes, b.bytes);
    assert_eq!(&a.bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert!(mac::page(doc.clone(), 0, &Password::default(), &[]).is_err());
    assert!(mac::page(doc, 3, &Password::default(), &[]).is_err());
    assert!(mac::page(Arc::new(b"bad PDF".to_vec()), 1, &Password::default(), &[]).is_err());
}

#[test]
fn a_locked_pdf_opens_only_with_its_password() {
    let doc = Arc::new(include_bytes!("tests/fixtures/locked.pdf").to_vec());
    let open = |typed: &Password| mac::page(doc.clone(), 1, typed, &[]).unwrap();
    assert!(matches!(
        open(&Password::default()),
        Content::Locked { wrong: false, .. }
    ));
    assert!(matches!(
        open(&Password::new("nope")),
        Content::Locked { wrong: true, .. }
    ));
    let page = open(&Password::new("sesame"));
    assert!(matches!(page, Content::Pdf { count: 1, .. }));
    assert!(!format!("{page:?}").contains("sesame"));
}

#[test]
fn media_checks_real_tracks_and_fails_gracefully() {
    let temp = tempfile::tempdir().unwrap();
    let p = temp.path().join("silent.wav");
    let mut wav = b"RIFF".to_vec();
    wav.extend(16036u32.to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(8000u32.to_le_bytes());
    wav.extend(16000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(16000u32.to_le_bytes());
    wav.resize(16044, 0);
    fs::write(&p, wav).unwrap();
    assert!(matches!(
        mac::media(&p, false).unwrap(),
        Content::Media { duration: Some(1) }
    ));
    assert!(mac::media(&p, true).is_err());
    let v = temp.path().join("color.mp4");
    fs::write(&v, include_bytes!("tests/fixtures/color.mp4")).unwrap();
    assert!(matches!(
        mac::media(&v, true).unwrap(),
        Content::Media { .. }
    ));
    fs::write(&p, b"not really audio").unwrap();
    assert!(mac::media(&p, false).is_err());
}

#[test]
fn oversized_pdf_is_not_read() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    tmp.as_file().set_len(64 * 1024 * 1024 + 1).unwrap();
    assert!(
        mac::pdf(std::fs::File::open(tmp.path()).unwrap())
            .unwrap_err()
            .contains("64 MiB")
    );
}

#[test]
fn attachment_wav_native_decoder_prepares_pcm_without_starting_playback() {
    let bytes = super::super::wav::fixture();
    let player = mac::WavPlayer::new(&bytes).expect("native PCM decoder");
    drop(bytes);
    let (start, duration, playing) = player.state();
    assert_eq!(start, 0.);
    assert!((duration - 1.).abs() < 0.01);
    assert!(!playing);
    player.seek(0.5);
    assert!((player.state().0 - 0.5).abs() < 0.01);
    assert!(!player.state().2);
    // The fixture is silent; measure the native player's clock rather than
    // claiming play works just because the decoder constructed an object.
    assert!(
        player.play(),
        "AVAudioPlayer did not start the in-memory WAV"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while player.state().0 <= 0.52 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        player.state().0 > 0.52,
        "native playback clock did not advance"
    );
    player.pause();
    assert!(!player.state().2);
    assert!(mac::WavPlayer::new(&[0; 100]).is_none());
}
