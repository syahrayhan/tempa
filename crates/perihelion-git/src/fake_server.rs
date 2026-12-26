//! A fake source host on loopback, and a way to run a test in a process of its own, which the
//! host settings of the whole process need.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};

const CHILD: &str = "PERIHELION_FAKE_FORGE";

/// Runs `test`, named with its module path, again in a folder of its own with `programs` first on `PATH`; `false` in
/// the process that only did that.
pub(crate) fn in_child(test: &str, programs: &[(&str, &str)]) -> Option<std::path::PathBuf> {
    if let Some(home) = std::env::var_os(CHILD) {
        return Some(home.into());
    }
    let tmp = tempfile::tempdir().unwrap();
    for (name, script) in programs {
        let path = tmp.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, tmp.path())
        .env("HOME", tmp.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("XDG_DATA_HOME")
        // The developer's own tokens are no part of a test.
        .env_remove("CAFE_TOKEN")
        .env_remove("CAFE_HOST")
        .env_remove("SRC_TOKEN")
        .env_remove("SRC_HOST")
        .env_remove("GH_HOST")
        .env_remove("GITLAB_HOST")
        .env_remove("GITLAB_TOKEN")
        .env_remove("GITLAB_ACCESS_TOKEN")
        .env_remove("OAUTH_TOKEN")
        .env("PATH", format!("{}:/usr/bin:/bin", tmp.path().display()))
        .status()
        .unwrap();
    assert!(status.success());
    None
}

/// A request the fake server got: `METHOD path`, its `Authorization` and its body.
#[derive(Clone, Debug)]
pub(crate) struct Got {
    pub line: String,
    pub auth: String,
    pub body: String,
}

/// Answers each request with what `answer` says: status, extra header, body. Status 0
/// hangs up without an answer.
pub(crate) fn serve(
    answer: impl Fn(&str) -> (u16, String, String) + Send + 'static,
) -> (String, Arc<Mutex<Vec<Got>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap().to_string();
    let got = Arc::new(Mutex::new(Vec::new()));
    let seen = got.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let line = line.trim_end().trim_end_matches(" HTTP/1.1").to_owned();
            let (mut auth, mut length) = (String::new(), 0);
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                let (name, value) = header.split_once(": ").unwrap_or((header, ""));
                match name.to_ascii_lowercase().as_str() {
                    "authorization" => auth = value.to_owned(),
                    "content-length" => length = value.parse().unwrap(),
                    _ => {}
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            seen.lock().unwrap().push(Got {
                line: line.clone(),
                auth,
                body: String::from_utf8(body).unwrap(),
            });
            let (status, header, body) = answer(&line);
            if status == 0 {
                continue;
            }
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n{header}\
                 \r\n{body}",
                body.len()
            );
        }
    });
    (at, got)
}
