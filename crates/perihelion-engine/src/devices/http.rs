//! The little HTTP the device panel needs, on loopback only: requests to the
//! hub, and serving the one video page to the web view.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

/// A hub answer is a device list or a screenshot; never more than this.
const MAX_BODY: u64 = 64 * 1024 * 1024;

pub(super) struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// One request to `127.0.0.1:port`.
pub(super) fn request(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
    timeout: Duration,
) -> Result<Response, String> {
    let fail = |e: std::io::Error| format!("The device hub did not answer: {e}");
    let stream = send(port, method, path, token, body, timeout).map_err(fail)?;
    read_response(&mut BufReader::new(stream)).map_err(fail)
}

fn send(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
    timeout: Duration,
) -> std::io::Result<TcpStream> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut head =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    if let Some(token) = token {
        head.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if body.is_some() {
        head.push_str("Content-Type: application/json\r\n");
    }
    let body = body.unwrap_or_default();
    head.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    stream.write_all(head.as_bytes())?;
    Ok(stream)
}

/// How often a quiet event stream is asked whether to stop.
const STOP_CHECK: Duration = Duration::from_millis(250);
/// One event is a line of JSON.
const MAX_LINE: u64 = 64 * 1024;

/// Hands each event of an event stream to `on_data`, until the hub ends it or
/// `stop` says so.
pub(super) fn events(
    port: u16,
    path: &str,
    token: &str,
    stop: &dyn Fn() -> bool,
    mut on_data: impl FnMut(&str),
) {
    let Ok(stream) = send(port, "GET", path, Some(token), None, STOP_CHECK) else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    while !stop() {
        let room = MAX_LINE - line.len() as u64;
        match reader.by_ref().take(room).read_until(b'\n', &mut line) {
            // Also a line with no room left.
            Ok(0) => return,
            Ok(_) if line.ends_with(b"\n") => {
                // The last chunk: the hub ended the answer.
                if line == b"0\r\n" {
                    return;
                }
                if let Some(data) = line.strip_prefix(b"data:") {
                    on_data(String::from_utf8_lossy(data).trim());
                }
                line.clear();
            }
            Ok(_) => {}
            // Nothing yet. What came of the line is kept.
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
    }
}

fn read_response(reader: &mut impl BufRead) -> std::io::Result<Response> {
    let invalid = || std::io::Error::other("the answer was not HTTP");
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(invalid)?;
    let (mut length, mut chunked) = (None, false);
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse::<u64>().ok();
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.trim().eq_ignore_ascii_case("chunked");
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            line.clear();
            reader.read_line(&mut line)?;
            let size = u64::from_str_radix(line.trim().split(';').next().unwrap_or_default(), 16)
                .map_err(|_| invalid())?;
            if size == 0 {
                break;
            }
            if size > MAX_BODY - body.len() as u64 {
                return Err(invalid());
            }
            reader.by_ref().take(size).read_to_end(&mut body)?;
            line.clear();
            reader.read_line(&mut line)?;
        }
    } else {
        reader
            .take(length.unwrap_or(MAX_BODY).min(MAX_BODY))
            .read_to_end(&mut body)?;
    }
    Ok(Response { status, body })
}

/// Serves `page` at `/` on a loopback port for as long as the process runs.
/// The hub lets a loopback page read its streams, which a custom scheme may
/// not. The page holds no secret: the token reaches it from the web view.
pub(super) fn serve_page(page: &'static str) -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|e| format!("Could not serve the device screen: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Could not serve the device screen: {e}"))?
        .port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || answer(stream, page));
        }
    });
    Ok(port)
}

fn answer(mut stream: TcpStream, page: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(&mut stream);
    let mut first = String::new();
    if reader.read_line(&mut first).is_err() {
        return;
    }
    let mut line = String::new();
    while reader.read_line(&mut line).is_ok_and(|read| read > 0) && !line.trim().is_empty() {
        line.clear();
    }
    let (status, body) = if first.starts_with("GET / ") {
        ("200 OK", page)
    } else {
        ("404 Not Found", "")
    };
    // Nothing but loopback may be reached from the page.
    let policy = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
                  connect-src http://127.0.0.1:* ws://127.0.0.1:*; img-src http://127.0.0.1:* blob:";
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Security-Policy: {policy}\r\nCache-Control: no-store\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}
