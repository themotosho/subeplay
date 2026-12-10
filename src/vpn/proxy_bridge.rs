use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use base64::Engine as _;

use super::wireguard::{AttachStreamCmd, WgTunnel};

#[derive(Clone)]
pub enum ProxyUpstream {
    WireGuard(Arc<WgTunnel>),
    Socks5 {
        host: String,
        port: u16,
        username: String,
        password: String,
    },
    Http {
        host: String,
        port: u16,
        username: String,
        password: String,
    },
}

/// Localhost-only HTTP/HTTPS CONNECT proxy bridge (`http://127.0.0.1:<port>`).
/// Allows libmpv / FFmpeg, yt-dlp, and ureq to route all traffic through WireGuard,
/// SOCKS5 (with remote DNS), or HTTP(S) VPN servers with zero admin rights.
pub struct LocalProxyBridge {
    port: u16,
    upstream: ProxyUpstream,
    stop_flag: Arc<AtomicBool>,
    rx_bytes: Arc<AtomicU64>,
    tx_bytes: Arc<AtomicU64>,
    accept_thread: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl LocalProxyBridge {
    pub fn start(upstream: ProxyUpstream) -> Result<Self, String> {
        // Pre-verify TCP reachability for SOCKS5 / HTTP proxy servers before claiming Connected.
        match &upstream {
            ProxyUpstream::Socks5 { host, port, .. } | ProxyUpstream::Http { host, port, .. } => {
                let addr = resolve_first(host, *port)?;
                TcpStream::connect_timeout(&addr, Duration::from_secs(6))
                    .map_err(|e| format!("Could not reach proxy {host}:{port} — {e}"))?;
            }
            ProxyUpstream::WireGuard(_) => {}
        }

        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed to bind local VPN proxy bridge: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to inspect local proxy port: {e}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to set listener nonblocking: {e}"))?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let rx_bytes = Arc::new(AtomicU64::new(0));
        let tx_bytes = Arc::new(AtomicU64::new(0));

        let stop_clone = Arc::clone(&stop_flag);
        let rx_clone = Arc::clone(&rx_bytes);
        let tx_clone = Arc::clone(&tx_bytes);
        let upstream_clone = upstream.clone();

        let accept_thread = thread::Builder::new()
            .name("aeonflux-vpn-bridge".to_string())
            .spawn(move || {
                while !stop_clone.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let up = upstream_clone.clone();
                            let rx = Arc::clone(&rx_clone);
                            let tx = Arc::clone(&tx_clone);
                            let _ = thread::spawn(move || {
                                let _ = handle_client(stream, up, rx, tx);
                            });
                        }
                        Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("Failed to spawn local proxy bridge thread: {e}"))?;

        Ok(Self {
            port,
            upstream,
            stop_flag,
            rx_bytes,
            tx_bytes,
            accept_thread: std::sync::Mutex::new(Some(accept_thread)),
        })
    }

    pub fn proxy_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn traffic_bytes(&self) -> (u64, u64) {
        match &self.upstream {
            ProxyUpstream::WireGuard(wg) => wg.traffic_bytes(),
            _ => (
                self.rx_bytes.load(Ordering::Relaxed),
                self.tx_bytes.load(Ordering::Relaxed),
            ),
        }
    }

    pub fn shutdown(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.accept_thread.lock() {
            if let Some(h) = guard.take() {
                let _ = h.join();
            }
        }
        if let ProxyUpstream::WireGuard(wg) = &self.upstream {
            wg.shutdown();
        }
    }
}

impl Drop for LocalProxyBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedProxyRequest {
    Connect {
        host: String,
        port: u16,
    },
    PlainHttp {
        host: String,
        port: u16,
        rewritten_head: Vec<u8>,
        raw_head: Vec<u8>,
    },
}

fn handle_client(
    mut client: TcpStream,
    upstream: ProxyUpstream,
    rx_bytes: Arc<AtomicU64>,
    tx_bytes: Arc<AtomicU64>,
) -> io::Result<()> {
    client.set_nonblocking(false)?;
    client.set_read_timeout(Some(Duration::from_secs(15)))?;
    client.set_write_timeout(Some(Duration::from_secs(15)))?;
    let _ = client.set_nodelay(true);

    let (header_bytes, leftover) = read_http_header(&mut client)?;
    let parsed = match parse_proxy_request(&header_bytes) {
        Ok(p) => p,
        Err(_) => {
            let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
            return Ok(());
        }
    };

    // Clear short handshake timeouts before long-lived video streaming relay.
    let _ = client.set_read_timeout(None);
    let _ = client.set_write_timeout(None);

    match upstream {
        ProxyUpstream::WireGuard(wg) => {
            let (host, port, send_connect_ok, mut initial_payload) = match parsed {
                ParsedProxyRequest::Connect { host, port } => (host, port, true, leftover),
                ParsedProxyRequest::PlainHttp {
                    host,
                    port,
                    mut rewritten_head,
                    ..
                } => {
                    rewritten_head.extend_from_slice(&leftover);
                    (host, port, false, rewritten_head)
                }
            };
            if wg
                .attach_stream(AttachStreamCmd {
                    host,
                    port,
                    client,
                    send_connect_ok,
                    initial_payload: std::mem::take(&mut initial_payload),
                })
                .is_err()
            {
                // Channel closed; stream dropped cleanly.
            }
            Ok(())
        }
        ProxyUpstream::Socks5 {
            host: proxy_host,
            port: proxy_port,
            username,
            password,
        } => {
            let (target_host, target_port, send_connect_ok, initial_payload) = match parsed {
                ParsedProxyRequest::Connect { host, port } => (host, port, true, leftover),
                ParsedProxyRequest::PlainHttp {
                    host,
                    port,
                    mut rewritten_head,
                    ..
                } => {
                    rewritten_head.extend_from_slice(&leftover);
                    (host, port, false, rewritten_head)
                }
            };

            let mut remote = match socks5_connect(
                &proxy_host,
                proxy_port,
                &username,
                &password,
                &target_host,
                target_port,
            ) {
                Ok(s) => s,
                Err(_) => {
                    let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                    return Ok(());
                }
            };

            if send_connect_ok {
                client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
            }
            if !initial_payload.is_empty() {
                remote.write_all(&initial_payload)?;
                tx_bytes.fetch_add(initial_payload.len() as u64, Ordering::Relaxed);
            }
            relay_bidirectional(client, remote, rx_bytes, tx_bytes);
            Ok(())
        }
        ProxyUpstream::Http {
            host: proxy_host,
            port: proxy_port,
            username,
            password,
        } => {
            let addr = match resolve_first(&proxy_host, proxy_port) {
                Ok(a) => a,
                Err(_) => {
                    let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                    return Ok(());
                }
            };
            let mut remote = match TcpStream::connect_timeout(&addr, Duration::from_secs(10)) {
                Ok(s) => s,
                Err(_) => {
                    let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                    return Ok(());
                }
            };
            let _ = remote.set_nodelay(true);

            let auth_header = if !username.is_empty() || !password.is_empty() {
                let b64 = base64::engine::general_purpose::STANDARD
                    .encode(format!("{username}:{password}"));
                Some(format!("Proxy-Authorization: Basic {b64}\r\n"))
            } else {
                None
            };

            let forward_head = match parsed {
                ParsedProxyRequest::Connect { host, port } => {
                    let mut h = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n");
                    if let Some(auth) = &auth_header {
                        h.push_str(auth);
                    }
                    h.push_str("\r\n");
                    h.into_bytes()
                }
                ParsedProxyRequest::PlainHttp { raw_head, .. } => {
                    inject_proxy_auth(&raw_head, auth_header.as_deref())
                }
            };

            remote.write_all(&forward_head)?;
            if !leftover.is_empty() {
                remote.write_all(&leftover)?;
            }
            tx_bytes.fetch_add((forward_head.len() + leftover.len()) as u64, Ordering::Relaxed);
            relay_bidirectional(client, remote, rx_bytes, tx_bytes);
            Ok(())
        }
    }
}

fn read_http_header(stream: &mut TcpStream) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 1024];
    loop {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF before HTTP headers completed",
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_header_end(&buf) {
            let leftover = buf.split_off(pos);
            return Ok((buf, leftover));
        }
        if buf.len() > 64 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP header too large",
            ));
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
}

fn parse_proxy_request(raw_head: &[u8]) -> Result<ParsedProxyRequest, String> {
    let text = std::str::from_utf8(raw_head).map_err(|_| "non-UTF8 HTTP header")?;
    let mut lines = text.split("\r\n");
    let req_line = lines.next().ok_or("empty request")?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next().ok_or("missing method")?;
    let target = parts.next().ok_or("missing target")?;
    let version = parts.next().unwrap_or("HTTP/1.1");

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(target, 443)?;
        return Ok(ParsedProxyRequest::Connect { host, port });
    }

    // Standard HTTP proxy request: e.g. `GET http://example.com:8080/live/ch1.ts HTTP/1.1`
    let (host, port, origin_path) = if let Some(rest) = target
        .strip_prefix("http://")
        .or_else(|| target.strip_prefix("HTTP://"))
    {
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let (h, p) = split_host_port(authority, 80)?;
        (h, p, path.to_string())
    } else {
        // Relative URI: read Host header.
        let mut host_hdr = None;
        for line in text.split("\r\n").skip(1) {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("host") {
                    host_hdr = Some(v.trim());
                    break;
                }
            }
        }
        let authority = host_hdr.ok_or("missing Host header")?;
        let (h, p) = split_host_port(authority, 80)?;
        (h, p, target.to_string())
    };

    let mut rewritten = format!("{method} {origin_path} {version}\r\n");
    let mut has_host = false;
    for line in text.split("\r\n").skip(1) {
        if line.is_empty() {
            break;
        }
        if let Some((k, _)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            if kl == "proxy-connection" || kl == "proxy-authorization" {
                continue;
            }
            if kl == "host" {
                has_host = true;
            }
        }
        rewritten.push_str(line);
        rewritten.push_str("\r\n");
    }
    if !has_host {
        if port == 80 {
            rewritten.push_str(&format!("Host: {host}\r\n"));
        } else {
            rewritten.push_str(&format!("Host: {host}:{port}\r\n"));
        }
    }
    rewritten.push_str("\r\n");

    Ok(ParsedProxyRequest::PlainHttp {
        host,
        port,
        rewritten_head: rewritten.into_bytes(),
        raw_head: raw_head.to_vec(),
    })
}

fn split_host_port(authority: &str, default_port: u16) -> Result<(String, u16), String> {
    let authority = authority.trim();
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']').ok_or("unclosed IPv6 bracket")?;
        let host = rest[..end].to_string();
        let after = &rest[end + 1..];
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>().map_err(|_| "invalid port")?
        } else {
            default_port
        };
        return Ok((host, port));
    }
    if let Some((h, p)) = authority.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            return Ok((h.to_string(), port));
        }
    }
    if authority.is_empty() {
        return Err("empty host".to_string());
    }
    Ok((authority.to_string(), default_port))
}

fn inject_proxy_auth(raw_head: &[u8], auth_header: Option<&str>) -> Vec<u8> {
    let Some(auth) = auth_header else {
        return raw_head.to_vec();
    };
    if raw_head.len() >= 4 && &raw_head[raw_head.len() - 4..] == b"\r\n\r\n" {
        let mut out = Vec::with_capacity(raw_head.len() + auth.len());
        out.extend_from_slice(&raw_head[..raw_head.len() - 2]);
        out.extend_from_slice(auth.as_bytes());
        out.extend_from_slice(b"\r\n");
        out
    } else {
        raw_head.to_vec()
    }
}

/// RFC 1928 + RFC 1929 SOCKS5 client with remote DNS resolution (ATYP = 0x03).
fn socks5_connect(
    proxy_host: &str,
    proxy_port: u16,
    username: &str,
    password: &str,
    target_host: &str,
    target_port: u16,
) -> io::Result<TcpStream> {
    let addr = resolve_first(proxy_host, proxy_port)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(10))?;
    let _ = s.set_nodelay(true);
    s.set_read_timeout(Some(Duration::from_secs(12)))?;
    s.set_write_timeout(Some(Duration::from_secs(12)))?;

    let use_auth = !username.is_empty() || !password.is_empty();
    if use_auth {
        // Offer No-Auth (0x00) and Username/Password (0x02)
        s.write_all(&[0x05, 0x02, 0x00, 0x02])?;
    } else {
        s.write_all(&[0x05, 0x01, 0x00])?;
    }

    let mut greeting_reply = [0u8; 2];
    s.read_exact(&mut greeting_reply)?;
    if greeting_reply[0] != 0x05 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid SOCKS5 version reply",
        ));
    }

    match greeting_reply[1] {
        0x00 => {}
        0x02 => {
            let u = username.as_bytes();
            let p = password.as_bytes();
            if u.len() > 255 || p.len() > 255 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SOCKS5 credentials too long",
                ));
            }
            let mut auth_req = Vec::with_capacity(3 + u.len() + p.len());
            auth_req.push(0x01);
            auth_req.push(u.len() as u8);
            auth_req.extend_from_slice(u);
            auth_req.push(p.len() as u8);
            auth_req.extend_from_slice(p);
            s.write_all(&auth_req)?;

            let mut auth_reply = [0u8; 2];
            s.read_exact(&mut auth_reply)?;
            if auth_reply[1] != 0x00 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "SOCKS5 authentication rejected",
                ));
            }
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "SOCKS5 proxy rejected authentication method",
            ));
        }
    }

    // Build CONNECT request with remote hostname resolution (ATYP = 0x03) when non-IP.
    let mut req = Vec::with_capacity(7 + target_host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(ip) = target_host.parse::<std::net::IpAddr>() {
        match ip {
            std::net::IpAddr::V4(v4) => {
                req.push(0x01);
                req.extend_from_slice(&v4.octets());
            }
            std::net::IpAddr::V6(v6) => {
                req.push(0x04);
                req.extend_from_slice(&v6.octets());
            }
        }
    } else {
        let host_bytes = target_host.as_bytes();
        if host_bytes.len() > 255 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Target hostname too long for SOCKS5",
            ));
        }
        req.push(0x03);
        req.push(host_bytes.len() as u8);
        req.extend_from_slice(host_bytes);
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    s.write_all(&req)?;

    let mut head = [0u8; 4];
    s.read_exact(&mut head)?;
    if head[0] != 0x05 || head[1] != 0x00 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("SOCKS5 connect failed (code {})", head[1]),
        ));
    }

    // Consume bound address + port from reply.
    match head[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            s.read_exact(&mut skip)?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            s.read_exact(&mut len)?;
            let mut skip = vec![0u8; len[0] as usize + 2];
            s.read_exact(&mut skip)?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            s.read_exact(&mut skip)?;
        }
        _ => {}
    }

    let _ = s.set_read_timeout(None);
    let _ = s.set_write_timeout(None);
    Ok(s)
}

fn relay_bidirectional(
    client: TcpStream,
    remote: TcpStream,
    rx_bytes: Arc<AtomicU64>,
    tx_bytes: Arc<AtomicU64>,
) {
    let Ok(mut c_read) = client.try_clone() else {
        return;
    };
    let mut c_write = client;
    let Ok(mut r_read) = remote.try_clone() else {
        return;
    };
    let mut r_write = remote;

    let t1 = thread::spawn(move || {
        let mut buf = [0u8; 32 * 1024];
        while let Ok(n) = c_read.read(&mut buf) {
            if n == 0 {
                break;
            }
            if r_write.write_all(&buf[..n]).is_err() {
                break;
            }
            tx_bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
        let _ = r_write.shutdown(std::net::Shutdown::Write);
    });

    let mut buf = [0u8; 32 * 1024];
    while let Ok(n) = r_read.read(&mut buf) {
        if n == 0 {
            break;
        }
        if c_write.write_all(&buf[..n]).is_err() {
            break;
        }
        rx_bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    let _ = c_write.shutdown(std::net::Shutdown::Write);
    let _ = t1.join();
}

fn resolve_first(host: &str, port: u16) -> Result<SocketAddr, String> {
    (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed for {host}:{port}: {e}"))?
        .next()
        .ok_or_else(|| format!("No address found for {host}:{port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_connect_and_plain_http_proxy_requests() {
        let connect_req = b"CONNECT test-streams.mux.dev:443 HTTP/1.1\r\nHost: test-streams.mux.dev:443\r\n\r\n";
        assert_eq!(
            parse_proxy_request(connect_req).unwrap(),
            ParsedProxyRequest::Connect {
                host: "test-streams.mux.dev".to_string(),
                port: 443,
            }
        );

        let get_req = b"GET http://example.com:8080/live/ch1.m3u8 HTTP/1.1\r\nHost: example.com:8080\r\nProxy-Connection: keep-alive\r\n\r\n";
        match parse_proxy_request(get_req).unwrap() {
            ParsedProxyRequest::PlainHttp {
                host,
                port,
                rewritten_head,
                ..
            } => {
                assert_eq!(host, "example.com");
                assert_eq!(port, 8080);
                let s = String::from_utf8(rewritten_head).unwrap();
                assert!(s.starts_with("GET /live/ch1.m3u8 HTTP/1.1\r\n"));
                assert!(!s.contains("Proxy-Connection"));
            }
            _ => panic!("expected PlainHttp"),
        }
    }
}
