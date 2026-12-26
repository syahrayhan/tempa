//! Recorded answers from a server on this computer. Open VSX is never asked.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::*;
use crate::Engine;

/// Path to status, extra header lines and body.
type Routes = HashMap<String, (u16, String, Vec<u8>)>;

struct Server {
    port: u16,
    routes: Arc<Mutex<Routes>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let routes = Arc::new(Mutex::new(Routes::new()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (answers, log) = (routes.clone(), asked.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let (answers, log) = (answers.clone(), log.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).ok()?;
                    let mut parts = line.split_whitespace();
                    let (method, target) = (parts.next()?.to_owned(), parts.next()?.to_owned());
                    let mut header = String::new();
                    while reader.read_line(&mut header).ok()? > 2 {
                        header.clear();
                    }
                    let path = target.split('?').next()?.to_owned();
                    log.lock().unwrap().push(format!("{method} {target}"));
                    let (status, headers, body) = answers
                        .lock()
                        .unwrap()
                        .get(&path)
                        .cloned()
                        .unwrap_or((404, String::new(), Vec::new()));
                    let head = format!(
                        "HTTP/1.1 {status} x\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                        body.len()
                    );
                    stream.write_all(head.as_bytes()).ok()?;
                    if method != "HEAD" {
                        stream.write_all(&body).ok()?;
                    }
                    Some(())
                });
            }
        });
        Self {
            port,
            routes,
            asked,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn put(&self, path: &str, body: impl Into<Vec<u8>>) {
        let answer = (200, String::new(), body.into());
        self.routes.lock().unwrap().insert(path.to_owned(), answer);
    }

    fn redirect(&self, path: &str, to: &str) {
        let answer = (302, format!("Location: {to}\r\n"), Vec::new());
        self.routes.lock().unwrap().insert(path.to_owned(), answer);
    }

    fn registry(&self) -> ThemeRegistry {
        ThemeRegistry::local(self.port)
    }
}

/// A ZIP of `files`, deflated.
fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let entries: Vec<_> = files
        .iter()
        .map(|&(name, data)| {
            let packed = miniz_oxide::deflate::compress_to_vec(data, 6);
            (name, packed, data.len() as u32)
        })
        .collect();
    zip_of(&entries)
}

/// A ZIP of deflated members, each with the size it claims to unpack to.
fn zip_of(entries: &[(&str, Vec<u8>, u32)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut directory = Vec::new();
    for (name, packed, size) in entries {
        let at = bytes.len() as u32;
        let name_length = (name.len() as u16).to_le_bytes();
        bytes.extend(b"PK\x03\x04");
        bytes.extend([20, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        bytes.extend((packed.len() as u32).to_le_bytes());
        bytes.extend(size.to_le_bytes());
        bytes.extend(name_length);
        bytes.extend([0, 0]);
        bytes.extend(name.as_bytes());
        bytes.extend(packed);
        directory.extend(b"PK\x01\x02");
        directory.extend([20, 0, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        directory.extend((packed.len() as u32).to_le_bytes());
        directory.extend(size.to_le_bytes());
        directory.extend(name_length);
        directory.extend([0; 12]);
        directory.extend(at.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let start = bytes.len() as u32;
    let count = (entries.len() as u16).to_le_bytes();
    bytes.extend(&directory);
    bytes.extend(b"PK\x05\x06");
    bytes.extend([0, 0, 0, 0]);
    bytes.extend(count);
    bytes.extend(count);
    bytes.extend((directory.len() as u32).to_le_bytes());
    bytes.extend(start.to_le_bytes());
    bytes.extend([0, 0]);
    bytes
}

const MANIFEST: &str = r#"{"publisher":"ada","name":"night","version":"1.0.0","license":"MIT",
    "contributes":{"themes":[
        {"label":"Night Dark","uiTheme":"vs-dark","path":"./themes/dark.json"},
        {"label":"Night Light","uiTheme":"vs","path":"themes/light.json"}]}}"#;

/// The dark theme includes a file with comments and takes its token colours from
/// a TextMate property list.
fn package() -> Vec<u8> {
    zip(&[
        ("extension/package.json", MANIFEST.as_bytes()),
        (
            "extension/themes/dark.json",
            br##"{"include":"./base/base.json","colors":{"editor.background":"#101010"}}"##,
        ),
        (
            "extension/themes/base/base.json",
            br##"{ // shared
                "colors":{"editor.background":"#000000","focusBorder":"#ff8800",},
                "tokenColors":"../tokens.tmTheme"}"##,
        ),
        (
            "extension/themes/tokens.tmTheme",
            br##"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>settings</key><array>
<dict><key>settings</key><dict><key>foreground</key><string>#eeeeee</string></dict></dict>
<dict><key>scope</key><string>comment</string>
<key>settings</key><dict><key>foreground</key><string>#778899</string></dict></dict>
</array></dict></plist>"##,
        ),
        (
            "extension/themes/light.json",
            br##"{"colors":{"editor.background":"#fafafa","editor.foreground":"#111111"}}"##,
        ),
    ])
}

/// Puts an extension `ada.night` with `package` on `server`.
fn publish(server: &Server, license: &str, package: Vec<u8>) {
    let detail = serde_json::json!({
        "namespace": "ada", "name": "night", "displayName": "Night", "version": "1.0.0",
        "license": license, "description": "Dark and light.", "downloadCount": 1234,
        "repository": "https://example.com/night",
        "files": {
            "manifest": server.url("/files/package.json"),
            "sha256": server.url("/files/sha256"),
            "download": server.url("/files/night.vsix"),
            "icon": server.url("/files/icon.png"),
        }
    });
    server.put(
        "/api/-/search",
        r#"{"extensions":[{"namespace":"ada","name":"night"}]}"#,
    );
    server.put("/api/ada/night", detail.to_string());
    server.put("/files/package.json", MANIFEST);
    server.put(
        "/files/sha256",
        format!("{}  night.vsix\n", sha256::hex(&package)),
    );
    // As Open VSX does, the file is sent from elsewhere.
    server.redirect("/files/night.vsix", &server.url("/cdn/night.vsix"));
    server.put("/cdn/night.vsix", package);
    server.put("/files/icon.png", b"png".to_vec());
}

#[test]
fn a_search_sends_the_words_only_and_keeps_what_can_be_installed() {
    let server = Server::start();
    publish(&server, "MIT", package());
    let registry = server.registry();
    assert!(
        registry
            .search("  ", ThemeSort::Downloads)
            .unwrap()
            .is_empty()
    );
    assert!(server.asked.lock().unwrap().is_empty());

    let found = registry.search(" night & day ", ThemeSort::Rating).unwrap();
    assert_eq!(found.len(), 1);
    let night = &found[0];
    assert_eq!(
        (
            night.name.as_str(),
            night.publisher.as_str(),
            night.downloads
        ),
        ("Night", "ada", 1234)
    );
    assert_eq!(night.icon.as_deref(), Some(&b"png"[..]));
    assert_eq!(
        night.source_url.as_deref(),
        Some("https://example.com/night")
    );
    assert_eq!(night.collection(), "open-vsx:ada.night");
    assert_eq!(
        server.asked.lock().unwrap()[0],
        "GET /api/-/search?query=night+%26+day&category=Themes&sortBy=rating&sortOrder=desc&size=16"
    );

    // A license that does not allow copying is left out.
    publish(&server, "Proprietary", package());
    assert!(
        registry
            .search("night", ThemeSort::Downloads)
            .unwrap()
            .is_empty()
    );

    server.put("/api/-/search", "not json");
    assert_eq!(
        registry.search("night", ThemeSort::Downloads).unwrap_err(),
        "Open VSX returned an unreadable response."
    );
    server.put("/api/-/search", vec![b' '; MAX_SEARCH as usize + 1]);
    assert_eq!(
        registry.search("night", ThemeSort::Downloads).unwrap_err(),
        "Open VSX returned an unexpectedly large response."
    );
    server.routes.lock().unwrap().clear();
    assert_eq!(
        registry.search("night", ThemeSort::Downloads).unwrap_err(),
        "Open VSX search is unavailable right now."
    );
}

#[test]
fn install_reads_includes_pairs_the_variants_and_replaces_on_update() {
    let server = Server::start();
    publish(&server, "MIT", package());
    let registry = server.registry();
    let night = registry
        .search("night", ThemeSort::Downloads)
        .unwrap()
        .remove(0);
    let themes = registry.download(&night).unwrap();
    assert_eq!(themes.len(), 1, "light and dark are one theme");
    let theme = &themes[0];
    assert_eq!(theme.name, "Night");
    assert!(theme.id.starts_with("ovx-theme-"));
    assert_eq!(theme.collection.as_deref(), Some("open-vsx:ada.night"));
    assert_eq!(theme.dark.as_ref().unwrap()["canvas"], "#101010");
    assert_eq!(theme.light.as_ref().unwrap()["canvas"], "#fafafa");
    // The included file's token colours and the property list's foreground.
    assert_eq!(theme.dark.as_ref().unwrap()["text"], "#eeeeee");
    assert_eq!(
        theme.dark_syntax["comment"].color.as_deref(),
        Some("#778899")
    );

    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(dir.path()).unwrap();
    let mine = engine
        .add_custom_theme(CustomTheme {
            name: "Mine".into(),
            ..Default::default()
        })
        .unwrap();
    engine
        .install_theme_collection(&night.collection(), themes.clone(), &[])
        .unwrap();
    let mut old = engine.custom_themes().unwrap();
    assert_eq!(old, [mine.clone(), themes[0].clone()]);
    // An update replaces the extension's themes, local edits and gone variants too.
    old[1].name = "Edited".into();
    old.push(CustomTheme {
        id: "gone".into(),
        collection: Some(night.collection()),
        ..Default::default()
    });
    engine.save_custom_themes(&old).unwrap();
    // Changed since the download began: nothing is written.
    let refused = engine.install_theme_collection(&night.collection(), themes.clone(), &themes);
    assert_eq!(
        refused.unwrap_err().to_string(),
        "Your installed themes changed while this package was downloading. Try again."
    );
    assert_eq!(engine.custom_themes().unwrap(), old);
    engine
        .install_theme_collection(&night.collection(), themes.clone(), &old[1..])
        .unwrap();
    assert_eq!(engine.custom_themes().unwrap(), [mine, themes[0].clone()]);
}

#[test]
fn a_download_that_does_not_match_or_leaves_open_vsx_is_refused() {
    let server = Server::start();
    publish(&server, "MIT", package());
    let registry = server.registry();
    let night = registry
        .search("night", ThemeSort::Downloads)
        .unwrap()
        .remove(0);

    server.put("/files/sha256", "0".repeat(64));
    assert_eq!(
        registry.download(&night).unwrap_err(),
        "That Open VSX theme failed its integrity check."
    );
    for elsewhere in [
        "https://example.com/night.vsix",
        "http://openvsx.eclipsecontent.org/night.vsix",
        "file:///etc/passwd",
    ] {
        server.redirect("/files/night.vsix", elsewhere);
        assert_eq!(
            registry.download(&night).unwrap_err(),
            "That Open VSX theme could not be downloaded."
        );
    }
    assert!(
        registry
            .follows("https://openvsx.eclipsecontent.org/a")
            .is_some()
    );
    assert!(
        ThemeRegistry::default()
            .own("https://open-vsx.org.example.com/a")
            .is_none()
    );
    assert!(
        ThemeRegistry::default()
            .own("http://open-vsx.org/a")
            .is_none()
    );

    server.put("/files/night.vsix", vec![0; MAX_VSIX as usize + 1]);
    assert_eq!(
        registry.download(&night).unwrap_err(),
        "That theme extension is too large to import safely."
    );
}

fn refused(package: Vec<u8>) -> String {
    let server = Server::start();
    publish(&server, "MIT", package);
    let registry = server.registry();
    let night = registry
        .search("night", ThemeSort::Downloads)
        .unwrap()
        .remove(0);
    registry.download(&night).unwrap_err()
}

/// The package with `dark` in place of its dark theme.
fn with_dark(dark: &[u8]) -> Vec<u8> {
    zip(&[
        ("extension/package.json", MANIFEST.as_bytes()),
        ("extension/themes/dark.json", dark),
        (
            "extension/themes/light.json",
            br##"{"colors":{"editor.background":"#fafafa"}}"##,
        ),
    ])
}

#[test]
fn a_hostile_package_is_refused_with_a_reason() {
    assert_eq!(
        refused(b"not a zip".to_vec()),
        "That extension package has no ZIP directory."
    );
    let many: Vec<String> = (0..5_001).map(|n| format!("extension/{n}")).collect();
    let many: Vec<(&str, &[u8])> = many.iter().map(|n| (n.as_str(), &b""[..])).collect();
    assert_eq!(
        refused(zip(&many)),
        "That extension package has too many files."
    );
    // Zeros that unpack a thousandfold.
    assert_eq!(
        refused(zip(&[("extension/bomb", &vec![0; 4 << 20])])),
        "That extension package has an unsafe compression ratio."
    );
    assert_eq!(
        refused(zip_of(&[("extension/big", vec![0; 1 << 20], 101 << 20)])),
        "That extension package expands beyond the safe import limit."
    );
    for name in ["../outside", "/etc/passwd", "extension/..\\..\\x"] {
        assert_eq!(
            refused(zip(&[(name, b"x")])),
            "Theme path escapes the extension package."
        );
    }
    // A theme file of 100 MB, as claimed and as it unpacks under a false claim.
    let mut entries = vec![(
        "extension/package.json",
        miniz_oxide::deflate::compress_to_vec(MANIFEST.as_bytes(), 6),
        MANIFEST.len() as u32,
    )];
    let packed: Vec<u8> = (0..600_000u32).flat_map(u32::to_le_bytes).collect();
    entries.push(("extension/themes/dark.json", packed.clone(), 100 << 20));
    assert_eq!(
        refused(zip_of(&entries)),
        "That extension package expands beyond the safe import limit."
    );
    entries[1].2 = 99 << 20;
    assert_eq!(
        refused(zip_of(&entries)),
        "extension/themes/dark.json is too large."
    );
    entries[1] = (
        "extension/themes/dark.json",
        miniz_oxide::deflate::compress_to_vec(&vec![b' '; MAX_THEME + 1], 1),
        1 << 10,
    );
    assert_eq!(
        refused(zip_of(&entries)),
        "extension/themes/dark.json is too large."
    );
    assert_eq!(
        refused(with_dark(b"{ broken")),
        "extension/themes/dark.json is not valid JSON."
    );
    assert_eq!(
        refused(with_dark(br#"{"include":"../../etc/passwd"}"#)),
        "Theme path escapes the extension package."
    );
    assert_eq!(
        refused(with_dark(br#"{"include":"dark.json"}"#)),
        "Theme includes contain a cycle."
    );
    assert_eq!(
        refused(with_dark(br#"{"include":"gone.json"}"#)),
        "extension/themes/gone.json is missing from the extension package."
    );
    let other = MANIFEST.replace("1.0.0", "6.6.6");
    assert_eq!(
        refused(zip(&[("extension/package.json", other.as_bytes())])),
        "That extension package does not match the selected Open VSX theme."
    );
}

#[test]
fn a_property_list_of_any_depth_is_read_without_harm() {
    let deep = format!(
        "<plist>{}{}</plist>",
        "<array>".repeat(15_000),
        "</array>".repeat(15_000)
    );
    assert!(textmate_rules(&deep).is_none());
    // Only the property list's own document type is skipped.
    let entities = r#"<!DOCTYPE x [<!ENTITY a "aaaa">]><plist><dict/></plist>"#;
    assert!(textmate_rules(entities).is_none());
}

#[test]
fn names_lose_their_appearance_words_as_t3_drops_them() {
    for (name, rest) in [
        ("Night Dark", "Night"),
        ("Night (Light)", "Night"),
        ("Night - dark, soft", "Night - , soft"),
        ("Darkness", "Darkness"),
        ("Light", ""),
    ] {
        assert_eq!(without_appearance(name), rest, "{name}");
    }
}

#[test]
fn filler_in_theme_files_is_not_kept() {
    // Forty themes, each mostly keys nothing reads.
    let filler: String = (0..6_000)
        .map(|n| format!(r#""key{n}":"value {n}","#))
        .collect();
    let theme = format!(
        r##"{{{filler}"colors":{{"editor.background":"#101010","made.up":"#ffffff",
            "focusBorder":"{}"}},
            "tokenColors":[{{"scope":"comment","name":"{}",
            "settings":{{"foreground":"#778899","extra":[{}0]}}}}]}}"##,
        "f".repeat(1_000),
        "n".repeat(1_000),
        "0,".repeat(1_000),
    );
    let names: Vec<String> = (0..40).map(|n| format!("extension/{n}.json")).collect();
    let entries: Vec<(&str, &[u8])> = names
        .iter()
        .map(|name| (name.as_str(), theme.as_bytes()))
        .collect();
    let package = zip(&entries);
    let mut files = Files {
        vsix: Vsix::open(&package).unwrap(),
        themes: HashMap::new(),
        read: 0,
        text: 0,
    };
    for name in &names {
        let theme = files.theme(name, &mut Vec::new()).unwrap();
        assert_eq!(
            theme["colors"],
            serde_json::json!({"editor.background": "#101010"})
        );
        assert_eq!(theme["tokenColors"][0]["settings"]["foreground"], "#778899");
    }
    let kept: usize = files
        .themes
        .values()
        .map(|theme| theme.to_string().len())
        .sum();
    assert!(kept < 40 * 200, "{kept} bytes kept");
}

#[test]
fn names_from_outside_are_one_plain_line() {
    let registry = ThemeRegistry::local(1);
    let file = "http://127.0.0.1:1/f";
    let mut detail = json!({
        "namespace": "ada", "name": "night", "version": "1", "license": "MIT",
        "displayName": format!("Ni\u{202e}ght\nTheme{}", "x".repeat(200)),
        "files": {"manifest": file, "sha256": file, "download": file}
    });
    let extension = registry.extension(&detail).unwrap().unwrap();
    assert_eq!(extension.name, format!("Night Theme{}", "x".repeat(69)));
    for namespace in ["a\nb", "a\u{202e}", "a/b", ""] {
        detail["namespace"] = namespace.into();
        assert!(registry.extension(&detail).is_none(), "{namespace:?}");
    }
}

#[test]
fn a_cancelled_request_ends_at_once() {
    // Accepts and never answers.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let registry =
        ThemeRegistry::local(listener.local_addr().unwrap().port()).cancelled_by(cancel.clone());
    let search = std::thread::spawn(move || registry.search("night", ThemeSort::Downloads));
    let connection = listener.accept().unwrap();
    let began = Instant::now();
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(search.join().unwrap().unwrap_err(), "Cancelled.");
    assert!(began.elapsed() < Duration::from_secs(5));
    drop(connection);
}
