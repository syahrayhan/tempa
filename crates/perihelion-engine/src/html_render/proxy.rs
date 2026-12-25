//! The only way a published page reaches the network: a SOCKS5 proxy on this
//! machine that resolves each name itself and connects only to a public
//! address it just checked, so neither a redirect nor a changed DNS answer
//! leads to this machine or its network. The same rule as T3 Code's.
//!
//! WebKit does not send loopback or local-subnet literals to a proxy, so the
//! web view also blocks those itself; see [`super::sandbox::content_rules`].

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::net::{ToSocketAddrs as _, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Connections at once; a page that asks for more waits its turn to fail.
const MAX_CONNECTIONS: usize = 64;
const STEP: Duration = Duration::from_secs(10);
/// A connection nothing has come through, either way, for this long is closed.
const IDLE: Duration = Duration::from_secs(120);

/// The port of the proxy, started on first use and kept while Perihelion runs.
pub fn public_proxy_port() -> Option<u16> {
    static PORT: OnceLock<Option<u16>> = OnceLock::new();
    *PORT.get_or_init(|| {
        serve(is_public, IDLE)
            .inspect_err(|error| log::warn!("the visual replies proxy did not start: {error}"))
            .ok()
    })
}

fn serve(allowed: fn(IpAddr) -> bool, idle: Duration) -> io::Result<u16> {
    static OPEN: AtomicUsize = AtomicUsize::new(0);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    std::thread::Builder::new()
        .name("visual-proxy".into())
        .spawn(move || {
            for client in listener.incoming().flatten() {
                if OPEN.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    OPEN.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let spawned = std::thread::Builder::new().spawn(move || {
                    if let Err(error) = tunnel(client, allowed, idle) {
                        log::debug!("visual replies proxy: {error}");
                    }
                    OPEN.fetch_sub(1, Ordering::SeqCst);
                });
                if spawned.is_err() {
                    OPEN.fetch_sub(1, Ordering::SeqCst);
                }
            }
        })?;
    Ok(port)
}

/// SOCKS5 (RFC 1928): no authentication, `CONNECT` only.
fn tunnel(mut client: TcpStream, allowed: fn(IpAddr) -> bool, idle: Duration) -> io::Result<()> {
    client.set_read_timeout(Some(STEP))?;
    let mut head = [0; 2];
    client.read_exact(&mut head)?;
    let mut methods = vec![0; usize::from(head[1])];
    client.read_exact(&mut methods)?;
    if head[0] != 5 || !methods.contains(&0) {
        return client.write_all(&[5, 0xff]);
    }
    client.write_all(&[5, 0])?;
    let mut request = [0; 4];
    client.read_exact(&mut request)?;
    let host = match request[3] {
        1 => {
            let mut ip = [0; 4];
            client.read_exact(&mut ip)?;
            Ipv4Addr::from(ip).to_string()
        }
        3 => {
            let mut length = [0];
            client.read_exact(&mut length)?;
            let mut name = vec![0; usize::from(length[0])];
            client.read_exact(&mut name)?;
            String::from_utf8_lossy(&name).into_owned()
        }
        4 => {
            let mut ip = [0; 16];
            client.read_exact(&mut ip)?;
            Ipv6Addr::from(ip).to_string()
        }
        _ => return reply(&mut client, 8),
    };
    let mut port = [0; 2];
    client.read_exact(&mut port)?;
    let port = u16::from_be_bytes(port);
    if request[0] != 5 || request[1] != 1 || port == 0 {
        return reply(&mut client, 7);
    }
    // One local answer refuses the name, so the choice of address cannot be raced.
    let addresses: Vec<SocketAddr> = (host.as_str(), port)
        .to_socket_addrs()
        .map(Iterator::collect)
        .unwrap_or_default();
    if addresses.is_empty() || !addresses.iter().all(|address| allowed(address.ip())) {
        return reply(&mut client, 2);
    }
    // One limit for all the addresses together; a dead one leaves time for the rest.
    let deadline = Instant::now() + STEP;
    let mut untried = addresses.len() as u32;
    let Some(upstream) = addresses.iter().find_map(|address| {
        let left = deadline.checked_duration_since(Instant::now())? / untried;
        untried -= 1;
        TcpStream::connect_timeout(address, left).ok()
    }) else {
        return reply(&mut client, 4);
    };
    reply(&mut client, 0)?;
    for stream in [&client, &upstream] {
        stream.set_read_timeout(Some(idle))?;
        stream.set_write_timeout(Some(idle))?;
    }
    let (mut from_client, mut to_upstream) = (client.try_clone()?, upstream.try_clone()?);
    let last = Arc::new(Mutex::new(Instant::now()));
    let heard = last.clone();
    let sending = std::thread::Builder::new().spawn(move || {
        pump(&mut from_client, &mut to_upstream, &heard, idle);
        let _ = to_upstream.shutdown(Shutdown::Write);
    })?;
    let (mut from_upstream, mut to_client) = (upstream, client);
    pump(&mut from_upstream, &mut to_client, &last, idle);
    let _ = to_client.shutdown(Shutdown::Both);
    let _ = from_upstream.shutdown(Shutdown::Both);
    let _ = sending.join();
    Ok(())
}

/// Copies one direction. A silent side is not closed while the other talks.
fn pump(from: &mut TcpStream, to: &mut TcpStream, last: &Mutex<Instant>, idle: Duration) {
    let last = || last.lock().unwrap_or_else(PoisonError::into_inner);
    let mut buffer = [0; 16 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => {
                if to.write_all(&buffer[..read]).is_err() {
                    return;
                }
                *last() = Instant::now();
            }
            Err(error) => match error.kind() {
                io::ErrorKind::Interrupted => {}
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut if last().elapsed() < idle => {}
                _ => return,
            },
        }
    }
}

fn reply(client: &mut TcpStream, code: u8) -> io::Result<()> {
    client.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0])
}

/// Whether `ip` is out on the internet: not this machine, its network, a
/// private or link-local range, or an IPv6 form that carries one of those.
fn is_public(ip: IpAddr) -> bool {
    // Binding only works for an address this machine holds, public ones too.
    let own = |ip: IpAddr| UdpSocket::bind((ip, 0)).is_ok();
    public_range(ip) && !own(ip)
}

fn public_range(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            !(a == 0
                || a == 10
                || a == 127
                || a >= 224
                || (a == 100 && (64..128).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..32).contains(&b))
                || (a == 192 && b == 168)
                || (a == 198 && (b == 18 || b == 19)))
        }
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return public_range(mapped.into());
            }
            let s = ip.segments();
            let embedded = |high: u16, low: u16| {
                let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
                public_range(Ipv4Addr::new(a, b, c, d).into())
            };
            // NAT64 and 6to4 carry an IPv4 address, which has to be public too.
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return embedded(s[6], s[7]);
            }
            if s[0] == 0x2002 {
                return embedded(s[1], s[2]);
            }
            !(s[..6] == [0; 6]
                || s[..3] == [0x64, 0xff9b, 1]
                || s[..2] == [0x2001, 0]
                || s[0] & 0xfe00 == 0xfc00
                || s[0] & 0xff80 == 0xfe80
                || s[0] >> 8 == 0xff)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_addresses_out_on_the_internet_are_public() {
        for local in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "fc00::1",
            "fd00:ec2::254",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "64:ff9b::a00:1",
            "64:ff9b:1::1",
            "2002:c0a8:101::1",
            "2001::1",
        ] {
            assert!(!public_range(local.parse().unwrap()), "{local}");
        }
        for public in [
            "1.1.1.1",
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "2606:4700:4700::1111",
            "64:ff9b::808:808",
        ] {
            assert!(public_range(public.parse().unwrap()), "{public}");
        }
    }

    /// The reply to `CONNECT host:port` and the stream it was asked on.
    fn connect(proxy: u16, host: &str, port: u16) -> (u8, TcpStream) {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy)).unwrap();
        stream.write_all(&[5, 1, 0]).unwrap();
        let mut greeting = [0; 2];
        stream.read_exact(&mut greeting).unwrap();
        let mut request = vec![5, 1, 0, 3, host.len() as u8];
        request.extend_from_slice(host.as_bytes());
        request.extend_from_slice(&port.to_be_bytes());
        stream.write_all(&request).unwrap();
        let mut reply = [0; 10];
        stream.read_exact(&mut reply).unwrap();
        (reply[1], stream)
    }

    #[test]
    fn a_name_of_this_machine_is_refused_and_an_allowed_one_is_joined() {
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        server.set_nonblocking(true).unwrap();
        let strict = serve(is_public, IDLE).unwrap();
        for host in ["127.0.0.1", "localhost"] {
            assert_eq!(connect(strict, host, port).0, 2, "{host}");
        }
        assert!(server.accept().is_err(), "nothing reached the server");

        server.set_nonblocking(false).unwrap();
        let echo = std::thread::spawn(move || {
            let (mut peer, _) = server.accept().unwrap();
            let mut said = [0; 4];
            peer.read_exact(&mut said).unwrap();
            peer.write_all(&said).unwrap();
        });
        let (code, mut stream) = connect(serve(|_| true, IDLE).unwrap(), "127.0.0.1", port);
        assert_eq!(code, 0);
        stream.write_all(b"ping").unwrap();
        let mut back = [0; 4];
        stream.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"ping");
        echo.join().unwrap();
    }

    #[test]
    fn a_silent_client_stays_while_the_server_talks_and_both_silent_end() {
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        let idle = Duration::from_millis(400);
        let talk = std::thread::spawn(move || {
            let (mut peer, _) = server.accept().unwrap();
            for _ in 0..12 {
                std::thread::sleep(Duration::from_millis(100));
                peer.write_all(b".").unwrap();
            }
            let mut said = [0; 4];
            peer.read_exact(&mut said).unwrap();
            // Silent from here: the proxy has to end it.
            assert_eq!(peer.read(&mut said).unwrap(), 0);
            said
        });
        let (code, mut stream) = connect(serve(|_| true, idle).unwrap(), "127.0.0.1", port);
        assert_eq!(code, 0);
        let mut ticks = [0; 12];
        stream.read_exact(&mut ticks).unwrap();
        stream.write_all(b"late").unwrap();
        assert_eq!(&talk.join().unwrap(), b"late");
    }
}
