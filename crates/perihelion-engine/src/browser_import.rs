//! Copies cookies from another browser on this Mac into a browser profile, as T3 Code does.
//!
//! Only what the user asked for is read, and nothing is written to the source browser. A
//! Chromium browser's key is in its own Keychain entry, which macOS asks about first.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

/// Safari's cookie file counts from 2001-01-01.
const APPLE_EPOCH: i64 = 978_307_200;
/// Chromium counts microseconds from 1601-01-01.
const WEBKIT_EPOCH: i64 = 11_644_473_600;
/// The most cookies a Safari file may list.
const MAX_SAFARI_COOKIES: usize = 100_000;
/// A Safari cookie record's fixed fields.
const SAFARI_RECORD: usize = 56;
/// An expiry past this is not a date.
const MAX_EXPIRY: f64 = 1e11;
/// The largest Safari cookie file read into memory.
const MAX_SAFARI_FILE: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportEngine {
    /// The Keychain service and account holding the key.
    Chromium(&'static str, &'static str),
    Firefox,
    Safari,
}

/// A browser found on this Mac.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportSource {
    pub name: &'static str,
    pub engine: ImportEngine,
    pub profiles: Vec<SourceProfile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceProfile {
    pub name: String,
    /// The file holding its cookies.
    pub cookies: PathBuf,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct ImportedCookie {
    pub name: String,
    pub value: String,
    /// With a leading dot, subdomains get it too.
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// Seconds since 1970; `None` for a session cookie.
    pub expires: Option<i64>,
    pub same_site: Option<&'static str>,
}

#[derive(Default)]
pub struct ImportedCookies {
    pub cookies: Vec<ImportedCookie>,
    /// Partitioned, expired or unreadable ones.
    pub skipped: usize,
}

const FULL_DISK_ACCESS: &str = "Give Perihelion Full Disk Access in System Settings → Privacy & \
                                Security, then retry.";
const UNREADABLE: &str = "The browser's cookie database could not be read. Quit the browser and \
                          retry.";

/// Name, folder under `Library/Application Support`, Keychain service and account.
const CHROMIUM: &[(&str, &str, &str, &str)] = &[
    ("Chrome", "Google/Chrome", "Chrome Safe Storage", "Chrome"),
    ("Chromium", "Chromium", "Chromium Safe Storage", "Chromium"),
    (
        "Microsoft Edge",
        "Microsoft Edge",
        "Microsoft Edge Safe Storage",
        "Microsoft Edge",
    ),
    (
        "Brave",
        "BraveSoftware/Brave-Browser",
        "Brave Safe Storage",
        "Brave",
    ),
    ("Vivaldi", "Vivaldi", "Vivaldi Safe Storage", "Vivaldi"),
    (
        "Opera",
        "com.operasoftware.Opera",
        "Opera Safe Storage",
        "Opera",
    ),
    ("Arc", "Arc/User Data", "Arc Safe Storage", "Arc"),
    ("Helium", "net.imput.helium", "Helium Storage Key", "Helium"),
];

/// The browsers under the home folder `home` that have cookies.
pub fn import_sources(home: &Path) -> Vec<ImportSource> {
    let support = home.join("Library/Application Support");
    let mut found = Vec::new();
    let mut add = |name, engine, profiles: Vec<SourceProfile>| {
        if !profiles.is_empty() {
            found.push(ImportSource {
                name,
                engine,
                profiles,
            });
        }
    };
    for &(name, folder, service, account) in CHROMIUM {
        add(
            name,
            ImportEngine::Chromium(service, account),
            chromium_profiles(&support.join(folder)),
        );
    }
    let safari =
        home.join("Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies");
    let safari = safari.is_file().then(|| SourceProfile {
        name: "Safari".into(),
        cookies: safari.clone(),
    });
    add("Safari", ImportEngine::Safari, safari.into_iter().collect());
    for (name, folder) in [("Firefox", "Firefox"), ("Zen", "zen")] {
        add(
            name,
            ImportEngine::Firefox,
            firefox_profiles(&support.join(folder)),
        );
    }
    found
}

fn chromium_profiles(root: &Path) -> Vec<SourceProfile> {
    let state = std::fs::read(root.join("Local State"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let mut declared: Vec<(String, String)> = state
        .as_ref()
        .and_then(|state| state["profile"]["info_cache"].as_object())
        .map(|cache| {
            cache
                .iter()
                .map(|(folder, info)| {
                    let name = info["name"].as_str().unwrap_or(folder).to_owned();
                    (folder.clone(), name)
                })
                .collect()
        })
        .unwrap_or_default();
    // The file is the other browser's: a folder name stays inside its own.
    declared.retain(|(folder, _)| !folder.contains('/') && folder != ".." && folder != ".");
    if declared.is_empty() {
        declared.push(("Default".into(), "Default".into()));
    }
    declared
        .into_iter()
        .filter_map(|(folder, name)| {
            let folder = root.join(folder);
            let cookies = [folder.join("Network/Cookies"), folder.join("Cookies")]
                .into_iter()
                .find(|file| file.is_file())?;
            Some(SourceProfile { name, cookies })
        })
        .collect()
}

fn firefox_profiles(root: &Path) -> Vec<SourceProfile> {
    let Ok(ini) = std::fs::read_to_string(root.join("profiles.ini")) else {
        return Vec::new();
    };
    let mut sections: Vec<(bool, Option<String>, Option<String>, bool)> = Vec::new();
    for line in ini.lines().map(str::trim) {
        if let Some(section) = line.strip_prefix('[') {
            sections.push((section.starts_with("Profile"), None, None, true));
        } else if let (Some(current), Some((key, value))) =
            (sections.last_mut(), line.split_once('='))
        {
            match key.trim() {
                "Name" => current.1 = Some(value.trim().to_owned()),
                "Path" => current.2 = Some(value.trim().to_owned()),
                "IsRelative" => current.3 = value.trim() == "1",
                _ => {}
            }
        }
    }
    sections
        .into_iter()
        .filter_map(|(is_profile, name, path, relative)| {
            let path = PathBuf::from(path.filter(|_| is_profile)?);
            if relative && (path.is_absolute() || path.components().any(|c| c.as_os_str() == ".."))
            {
                return None;
            }
            let name = name.unwrap_or_else(|| path.display().to_string());
            let cookies = if relative { root.join(path) } else { path }.join("cookies.sqlite");
            cookies.is_file().then_some(SourceProfile { name, cookies })
        })
        .collect()
}

/// Reads `profile`'s cookies. `secret` answers for a Chromium browser's Keychain entry.
pub fn read_browser_cookies(
    engine: ImportEngine,
    profile: &SourceProfile,
    secret: impl FnOnce(&str, &str) -> Result<Vec<u8>, String>,
) -> Result<ImportedCookies, String> {
    let now = perihelion_core::now_ms() / 1000;
    let mut read = match engine {
        ImportEngine::Firefox => read_firefox(&profile.cookies),
        ImportEngine::Safari => read_safari(&profile.cookies),
        ImportEngine::Chromium(service, account) => {
            let key = chromium_key(&secret(service, account)?)?;
            read_chromium(&profile.cookies, &key)
        }
    }?;
    let before = read.cookies.len();
    read.cookies
        .retain(|cookie| usable(cookie) && cookie.expires.is_none_or(|expires| expires > now));
    read.skipped += before - read.cookies.len();
    Ok(read)
}

/// Whether a cookie can be handed on as written. The other browser's file is not trusted.
fn usable(cookie: &ImportedCookie) -> bool {
    let plain = |text: &str| !text.contains(';') && !text.chars().any(char::is_control);
    !cookie.name.is_empty()
        && !cookie.domain.trim_start_matches('.').is_empty()
        && !cookie.domain.contains(['/', ' '])
        && plain(&cookie.domain)
        && plain(&cookie.name)
        && !cookie.name.contains('=')
        && plain(&cookie.value)
        && plain(&cookie.path)
}

/// The browser's Keychain entry. macOS asks the user before it answers.
pub fn browser_keychain_secret(service: &str, account: &str) -> Result<Vec<u8>, String> {
    #[cfg(target_os = "macos")]
    {
        security_framework::passwords::get_generic_password(service, account).map_err(|error| {
            // errSecItemNotFound
            if error.code() == -25300 {
                "No encryption key in your Keychain. Sign in to that browser once, then retry."
                    .into()
            } else {
                "Needs Keychain access to read its cookies.".into()
            }
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (service, account);
        Err("Importing from this browser isn't possible on this platform.".into())
    }
}

fn open(file: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| UNREADABLE.to_owned())
}

fn read_firefox(file: &Path) -> Result<ImportedCookies, String> {
    let read = || -> rusqlite::Result<ImportedCookies> {
        let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        // Containers and partitioned cookies would merge separate sign-ins.
        let skipped: i64 = db.query_row(
            "SELECT count(*) FROM moz_cookies WHERE originAttributes <> ''",
            [],
            |row| row.get(0),
        )?;
        let mut statement = db.prepare(
            "SELECT host, name, value, path, expiry, isSecure, isHttpOnly, sameSite \
             FROM moz_cookies WHERE originAttributes = ''",
        )?;
        let cookies = statement
            .query_map([], |row| {
                let expiry: i64 = row.get(4)?;
                Ok(ImportedCookie {
                    domain: row.get(0)?,
                    name: row.get(1)?,
                    value: row.get(2)?,
                    path: row.get(3)?,
                    // Schema 16 and later count milliseconds.
                    expires: (expiry > 0).then_some(if version >= 16 {
                        expiry / 1000
                    } else {
                        expiry
                    }),
                    secure: row.get::<_, i64>(5)? != 0,
                    http_only: row.get::<_, i64>(6)? != 0,
                    same_site: match row.get::<_, Option<i64>>(7)? {
                        Some(1) => Some("Lax"),
                        Some(2) => Some("Strict"),
                        _ => None,
                    },
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ImportedCookies {
            cookies,
            skipped: usize::try_from(skipped).unwrap_or(0),
        })
    };
    read().map_err(|_| UNREADABLE.to_owned())
}

fn read_chromium(file: &Path, key: &[u8; 16]) -> Result<ImportedCookies, String> {
    let db = open(file)?;
    let read = || -> rusqlite::Result<ImportedCookies> {
        let version: i64 = db
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'version'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        let partition = if version >= 15 {
            "top_frame_site_key"
        } else {
            "''"
        };
        let mut statement = db.prepare(&format!(
            "SELECT host_key, name, value, encrypted_value, path, expires_utc / 1000000, \
             is_secure, is_httponly, samesite, {partition} FROM cookies"
        ))?;
        let mut rows = statement.query([])?;
        let mut read = ImportedCookies::default();
        while let Some(row) = rows.next()? {
            let domain: String = row.get(0)?;
            let encrypted: Vec<u8> = row.get(3)?;
            let value = if encrypted.is_empty() {
                Some(row.get::<_, String>(2)?)
            } else {
                decrypt(&encrypted, key, &domain, version)
            };
            let partitioned = !row.get::<_, String>(9)?.is_empty();
            let Some(value) = value.filter(|_| !partitioned) else {
                read.skipped += 1;
                continue;
            };
            let expires: i64 = row.get(5)?;
            read.cookies.push(ImportedCookie {
                name: row.get(1)?,
                value,
                domain,
                path: row.get(4)?,
                expires: (expires > 0).then_some(expires.saturating_sub(WEBKIT_EPOCH)),
                secure: row.get::<_, i64>(6)? != 0,
                http_only: row.get::<_, i64>(7)? != 0,
                same_site: match row.get::<_, i64>(8)? {
                    1 => Some("Lax"),
                    2 => Some("Strict"),
                    _ => None,
                },
            });
        }
        Ok(read)
    };
    read().map_err(|_| UNREADABLE.to_owned())
}

/// A `v10` value: AES-128-CBC, and from schema 24 bound to its host by a SHA-256 in front.
fn decrypt(encrypted: &[u8], key: &[u8; 16], domain: &str, version: i64) -> Option<String> {
    let payload = encrypted.strip_prefix(b"v10")?;
    let mut plain = aes_cbc_decrypt(payload, key)?;
    if version >= 24 {
        if plain.get(..32)? != crate::sha256::digest(domain.as_bytes()) {
            return None;
        }
        plain.drain(..32);
    }
    String::from_utf8(plain).ok()
}

#[cfg(target_os = "macos")]
mod common_crypto {
    // CommonCrypto, part of libSystem.
    unsafe extern "C" {
        pub fn CCKeyDerivationPBKDF(
            algorithm: u32,
            password: *const u8,
            password_len: usize,
            salt: *const u8,
            salt_len: usize,
            prf: u32,
            rounds: u32,
            derived_key: *mut u8,
            derived_key_len: usize,
        ) -> i32;
        pub fn CCCrypt(
            op: u32,
            alg: u32,
            options: u32,
            key: *const u8,
            key_len: usize,
            iv: *const u8,
            data_in: *const u8,
            data_in_len: usize,
            data_out: *mut u8,
            data_out_available: usize,
            data_out_moved: *mut usize,
        ) -> i32;
    }
}

/// The cookie key Chromium derives from its Keychain entry on macOS.
fn chromium_key(secret: &[u8]) -> Result<[u8; 16], String> {
    #[cfg(target_os = "macos")]
    {
        const SALT: &[u8] = b"saltysalt";
        let mut key = [0; 16];
        // PBKDF2 with HMAC-SHA1, 1003 rounds.
        // SAFETY: each pointer is passed with the length of its own buffer.
        let status = unsafe {
            common_crypto::CCKeyDerivationPBKDF(
                2,
                secret.as_ptr(),
                secret.len(),
                SALT.as_ptr(),
                SALT.len(),
                1,
                1003,
                key.as_mut_ptr(),
                key.len(),
            )
        };
        if status == 0 {
            return Ok(key);
        }
    }
    let _ = secret;
    Err(UNREADABLE.into())
}

fn aes_cbc_decrypt(data: &[u8], key: &[u8; 16]) -> Option<Vec<u8>> {
    #[cfg(target_os = "macos")]
    {
        let iv = [b' '; 16];
        let mut out = vec![0; data.len() + 16];
        let mut moved = 0;
        // Decrypt, AES, PKCS7 padding.
        // SAFETY: each pointer is passed with the length of its own buffer.
        let status = unsafe {
            common_crypto::CCCrypt(
                1,
                0,
                1,
                key.as_ptr(),
                key.len(),
                iv.as_ptr(),
                data.as_ptr(),
                data.len(),
                out.as_mut_ptr(),
                out.len(),
                &mut moved,
            )
        };
        (status == 0).then(|| {
            out.truncate(moved);
            out
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (data, key);
        None
    }
}

fn read_safari(file: &Path) -> Result<ImportedCookies, String> {
    use std::io::Read as _;
    let failed = |error: std::io::Error| {
        // macOS answers "operation not permitted" without Full Disk Access.
        if error.raw_os_error() == Some(1) {
            FULL_DISK_ACCESS.to_owned()
        } else {
            UNREADABLE.to_owned()
        }
    };
    let mut bytes = Vec::new();
    std::fs::File::open(file)
        .map_err(failed)?
        .take(MAX_SAFARI_FILE)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    let cookies = parse_binary_cookies(&bytes).ok_or_else(|| UNREADABLE.to_owned())?;
    Ok(ImportedCookies {
        cookies,
        skipped: 0,
    })
}

/// Safari's `Cookies.binarycookies`: a big-endian page table, then little-endian pages.
fn parse_binary_cookies(bytes: &[u8]) -> Option<Vec<ImportedCookie>> {
    let be = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    if bytes.get(..4)? != b"cook" {
        return None;
    }
    let pages = be(4)? as usize;
    let mut start = 8usize.checked_add(pages.checked_mul(4)?)?;
    let mut cookies = Vec::new();
    for page in 0..pages {
        let size = be(8 + page * 4)? as usize;
        let page = bytes.get(start..start.checked_add(size)?)?;
        start += size;
        let le = |from: &[u8], at: usize| {
            Some(u32::from_le_bytes(from.get(at..at.checked_add(4)?)?.try_into().ok()?) as usize)
        };
        let count = le(page, 4)?;
        // Tag, count, one offset each, and a closing zero.
        let table = count.checked_mul(4)?.checked_add(12)?;
        if table > page.len() || cookies.len().saturating_add(count) > MAX_SAFARI_COOKIES {
            return None;
        }
        let mut records = Vec::with_capacity(count);
        for index in 0..count {
            let at = le(page, 8 + index * 4)?;
            let length = le(page, at)?;
            if at < table || length < SAFARI_RECORD {
                return None;
            }
            records.push((at, at.checked_add(length).filter(|&end| end <= page.len())?));
        }
        // Records over one another would make cookies the file does not hold.
        records.sort_unstable();
        if records.windows(2).any(|pair| pair[1].0 < pair[0].1) {
            return None;
        }
        for (at, end) in records {
            let cookie = &page[at..end];
            let text = |field: usize| {
                let at = le(cookie, field)?;
                if at < SAFARI_RECORD || at >= cookie.len() {
                    return None;
                }
                let from = &cookie[at..];
                let end = from
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or(from.len());
                Some(String::from_utf8_lossy(&from[..end]).into_owned())
            };
            let flags = le(cookie, 8)?;
            let expiry = f64::from_le_bytes(cookie.get(40..48)?.try_into().ok()?);
            let path = text(24)?;
            cookies.push(ImportedCookie {
                domain: text(16)?,
                name: text(20)?,
                path: if path.is_empty() { "/".into() } else { path },
                value: text(28)?,
                secure: flags & 1 != 0,
                http_only: flags & 4 != 0,
                // An expiry that is not a date leaves a session cookie.
                expires: (expiry > 0. && expiry < MAX_EXPIRY).then(|| expiry as i64 + APPLE_EPOCH),
                // Safari's flag is undocumented; guessing None would widen the cookie.
                same_site: Some("Lax"),
            });
        }
    }
    Some(cookies)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn write(file: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, bytes).unwrap();
    }

    fn no_keychain(_: &str, _: &str) -> Result<Vec<u8>, String> {
        panic!("no Keychain entry is asked for here")
    }

    fn source(sources: &[ImportSource], name: &str) -> ImportSource {
        sources.iter().find(|s| s.name == name).unwrap().clone()
    }

    #[test]
    fn a_firefox_profile_is_found_and_read_without_containers_or_old_cookies() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("Library/Application Support/Firefox");
        write(
            &root.join("profiles.ini"),
            b"[Install1]\nDefault=Profiles/a\n\n[Profile0]\nName=Work\nIsRelative=1\n\
              Path=Profiles/a\n\n[Profile1]\nName=Out\nIsRelative=1\nPath=../../x\n",
        );
        assert!(import_sources(home.path()).is_empty(), "no cookie file yet");
        std::fs::create_dir_all(root.join("Profiles/a")).unwrap();
        let db = Connection::open(root.join("Profiles/a/cookies.sqlite")).unwrap();
        db.execute_batch(
            "PRAGMA user_version = 16;
             CREATE TABLE moz_cookies (host, name, value, path, expiry, isSecure, isHttpOnly,
                                       sameSite, originAttributes);
             INSERT INTO moz_cookies VALUES
               ('.example.com','sid','abc','/',9999999999000,1,1,1,''),
               ('example.com','old','x','/',1000,0,0,0,''),
               ('example.com','bad','a;b','/',9999999999000,0,0,0,''),
               ('example.com','box','x','/',9999999999000,0,0,0,'^userContextId=1');",
        )
        .unwrap();
        drop(db);
        let sources = import_sources(home.path());
        let firefox = source(&sources, "Firefox");
        assert_eq!(firefox.profiles.len(), 1);
        assert_eq!(firefox.profiles[0].name, "Work");
        let read = read_browser_cookies(firefox.engine, &firefox.profiles[0], no_keychain).unwrap();
        assert_eq!(read.skipped, 3);
        let [cookie] = &read.cookies[..] else {
            panic!("{}", read.cookies.len());
        };
        assert_eq!(
            (&*cookie.domain, &*cookie.name, &*cookie.value),
            (".example.com", "sid", "abc")
        );
        assert_eq!(cookie.expires, Some(9_999_999_999));
        assert!(cookie.secure && cookie.http_only);
        assert_eq!(cookie.same_site, Some("Lax"));
    }

    #[test]
    fn a_chromium_profile_is_decrypted_with_the_key_it_is_asked_for() {
        // Made with OpenSSL: PBKDF2-SHA1("made up", "saltysalt", 1003, 16), AES-128-CBC,
        // an IV of spaces, over SHA-256(".example.com") followed by "secret value".
        const ENCRYPTED: &str = "763130bfdad9762398338a5c5d9f76e6a141715b96d00362df0b9ddbd8714fd853b56f66ef9bd6f9ea9c3af091095f957f81f5";
        let home = tempfile::tempdir().unwrap();
        let root = home
            .path()
            .join("Library/Application Support/Google/Chrome");
        write(
            &root.join("Local State"),
            br#"{"profile":{"info_cache":{"Profile 1":{"name":"Me"},"../x":{"name":"Out"}}}}"#,
        );
        std::fs::create_dir_all(root.join("Profile 1/Network")).unwrap();
        let db = Connection::open(root.join("Profile 1/Network/Cookies")).unwrap();
        db.execute_batch(&format!(
            "CREATE TABLE meta (key, value);
             INSERT INTO meta VALUES ('version', '24');
             CREATE TABLE cookies (host_key, name, value, encrypted_value BLOB, path, expires_utc,
                                   is_secure, is_httponly, samesite, top_frame_site_key);
             INSERT INTO cookies VALUES
               ('.example.com','sid','',X'{ENCRYPTED}','/',0,1,0,2,''),
               ('.other.com','moved','',X'{ENCRYPTED}','/',0,1,0,2,''),
               ('.example.com','chips','v',X'','/',0,1,0,2,'https://a.test');"
        ))
        .unwrap();
        drop(db);
        let chrome = source(&import_sources(home.path()), "Chrome");
        assert_eq!(chrome.profiles.len(), 1);
        assert_eq!(chrome.profiles[0].name, "Me");
        let read = read_browser_cookies(chrome.engine, &chrome.profiles[0], |service, account| {
            assert_eq!((service, account), ("Chrome Safe Storage", "Chrome"));
            Ok(b"made up".to_vec())
        })
        .unwrap();
        // Bound to another host, and partitioned.
        assert_eq!(read.skipped, 2);
        assert_eq!(read.cookies.len(), 1);
        assert_eq!(read.cookies[0].value, "secret value");
        assert_eq!(read.cookies[0].same_site, Some("Strict"));
        assert_eq!(read.cookies[0].expires, None);

        let denied = read_browser_cookies(chrome.engine, &chrome.profiles[0], |_, _| {
            Err("denied".into())
        });
        assert_eq!(denied.err().as_deref(), Some("denied"));
    }

    #[test]
    fn a_safari_cookie_file_is_parsed_and_a_cut_one_refused() {
        let strings = [".example.com\0", "sid\0", "/\0", "abc\0"];
        let mut record = vec![0; 56];
        let mut at = 56u32;
        for (field, text) in [16, 20, 24, 28].into_iter().zip(strings) {
            record[field..field + 4].copy_from_slice(&at.to_le_bytes());
            at += text.len() as u32;
        }
        record.extend(strings.concat().bytes());
        record[0..4].copy_from_slice(&at.to_le_bytes());
        record[8..12].copy_from_slice(&5u32.to_le_bytes());
        record[40..48].copy_from_slice(&1_000_000_000f64.to_le_bytes());
        let mut page = vec![0, 0, 1, 0];
        page.extend(1u32.to_le_bytes());
        page.extend(16u32.to_le_bytes());
        page.extend(0u32.to_le_bytes());
        page.extend(&record);
        let mut file = b"cook".to_vec();
        file.extend(1u32.to_be_bytes());
        file.extend((page.len() as u32).to_be_bytes());
        file.extend(&page);

        let cookies = parse_binary_cookies(&file).unwrap();
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].domain, ".example.com");
        assert_eq!((&*cookies[0].name, &*cookies[0].value), ("sid", "abc"));
        assert!(cookies[0].secure && cookies[0].http_only);
        assert_eq!(cookies[0].expires, Some(1_000_000_000 + APPLE_EPOCH));
        // Where the record begins in the file: magic, page count and size, then its page.
        let start = 12 + 16;
        for expiry in [f64::INFINITY, f64::NAN, 1e300] {
            let mut odd = file.clone();
            odd[start + 40..start + 48].copy_from_slice(&expiry.to_le_bytes());
            assert_eq!(
                parse_binary_cookies(&odd).unwrap()[0].expires,
                None,
                "{expiry}"
            );
        }
        // The same record listed twice overlaps itself.
        let mut page = vec![0, 0, 1, 0];
        page.extend(2u32.to_le_bytes());
        page.extend(20u32.to_le_bytes());
        page.extend(20u32.to_le_bytes());
        page.extend(0u32.to_le_bytes());
        page.extend(&record);
        let mut twice = b"cook".to_vec();
        twice.extend(1u32.to_be_bytes());
        twice.extend((page.len() as u32).to_be_bytes());
        twice.extend(&page);
        assert!(parse_binary_cookies(&twice).is_none());
        assert!(parse_binary_cookies(&file[..file.len() - 3]).is_none());
        assert!(parse_binary_cookies(b"nope").is_none());
    }
}
