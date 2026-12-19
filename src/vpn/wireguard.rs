use std::collections::{HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::dns::{self, QueryHandle};
use smoltcp::socket::tcp;
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{DnsQueryType, HardwareAddress, IpAddress, IpCidr, Ipv4Address, Ipv6Address};
use zeroize::Zeroize;

use super::wireguard_conf::WireGuardConfig;
use crate::security;

const TCP_RX_BUF: usize = 128 * 1024;
const TCP_TX_BUF: usize = 64 * 1024;
const MAX_DNS_QUERIES: usize = 16;
const MAX_RX_QUEUE_PKTS: usize = 4096;
const MAX_UDP_PKTS_PER_TICK: usize = 64;
const MAX_ACTIVE_STREAMS: usize = 128;

struct WgVirtualDevice {
    rx_queue: VecDeque<Vec<u8>>,
    tx_queue: VecDeque<Vec<u8>>,
    mtu: usize,
}

impl WgVirtualDevice {
    fn new(mtu: usize) -> Self {
        Self {
            rx_queue: VecDeque::new(),
            tx_queue: VecDeque::new(),
            mtu,
        }
    }
}

struct WgRxToken(Vec<u8>);
impl RxToken for WgRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

struct WgTxToken<'a>(&'a mut VecDeque<Vec<u8>>);
impl<'a> TxToken for WgTxToken<'a> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let res = f(&mut buf);
        self.0.push_back(buf);
        res
    }
}

impl Device for WgVirtualDevice {
    type RxToken<'a> = WgRxToken;
    type TxToken<'a> = WgTxToken<'a>;

    fn receive(&mut self, _timestamp: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let pkt = self.rx_queue.pop_front()?;
        Some((WgRxToken(pkt), WgTxToken(&mut self.tx_queue)))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(WgTxToken(&mut self.tx_queue))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

pub struct AttachStreamCmd {
    pub host: String,
    pub port: u16,
    pub client: TcpStream,
    /// If true, send `HTTP/1.1 200 Connection Established` to `client` once TCP connects.
    pub send_connect_ok: bool,
    /// Optional initial bytes (e.g., rewritten plain HTTP request) to write to the remote socket.
    pub initial_payload: Vec<u8>,
}

enum ConnPhase {
    ResolvingDns {
        query: QueryHandle,
        tried_v6: bool,
        started_at: Instant,
    },
    Connecting {
        handle: SocketHandle,
        local_port: u16,
        started_at: Instant,
    },
    Active {
        handle: SocketHandle,
        local_port: u16,
    },
}

struct ActiveStream {
    host: String,
    port: u16,
    client: TcpStream,
    send_connect_ok: bool,
    to_remote: VecDeque<u8>,
    to_client: VecDeque<u8>,
    client_eof: bool,
    phase: ConnPhase,
}

/// Userspace pure-Rust WireGuard tunnel powered by `boringtun` + `smoltcp`.
/// Runs with zero root/admin privileges and zero OS TUN devices on macOS & Windows.
pub struct WgTunnel {
    cmd_tx: Sender<AttachStreamCmd>,
    stop_flag: Arc<AtomicBool>,
    rx_bytes: Arc<AtomicU64>,
    tx_bytes: Arc<AtomicU64>,
    worker: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl WgTunnel {
    pub fn connect(config: &WireGuardConfig) -> Result<Arc<Self>, String> {
        let mut priv_bytes = config.private_key_bytes()?;
        let pub_bytes = config.peer_public_key_bytes()?;
        let mut psk_bytes = config.preshared_key_bytes()?;

        let endpoint_addr: SocketAddr = config
            .endpoint
            .to_socket_addrs()
            .map_err(|e| format!("Could not resolve WireGuard endpoint '{}': {e}", config.endpoint))?
            .next()
            .ok_or_else(|| format!("No IP address found for endpoint '{}'", config.endpoint))?;

        let bind_addr: SocketAddr = match endpoint_addr {
            SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
        };
        let udp = UdpSocket::bind(bind_addr)
            .map_err(|e| format!("Failed to bind local UDP socket: {e}"))?;
        udp.connect(endpoint_addr)
            .map_err(|e| format!("Failed to connect UDP socket to {endpoint_addr}: {e}"))?;
        udp.set_nonblocking(true)
            .map_err(|e| format!("Failed setting UDP socket nonblocking: {e}"))?;

        let tunn_idx = (security::random_u64() as u32) | 1;
        let tunn = Tunn::new(
            StaticSecret::from(priv_bytes),
            PublicKey::from(pub_bytes),
            psk_bytes,
            config.persistent_keepalive,
            tunn_idx,
            None,
        );
        priv_bytes.zeroize();
        if let Some(ref mut psk) = psk_bytes {
            psk.zeroize();
        }

        let (cmd_tx, cmd_rx) = mpsc::channel::<AttachStreamCmd>();
        let (hs_tx, hs_rx) = mpsc::channel::<Result<(), String>>();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let rx_bytes = Arc::new(AtomicU64::new(0));
        let tx_bytes = Arc::new(AtomicU64::new(0));

        let stop_clone = Arc::clone(&stop_flag);
        let rx_clone = Arc::clone(&rx_bytes);
        let tx_clone = Arc::clone(&tx_bytes);
        let cfg_clone = config.clone();

        let worker = thread::Builder::new()
            .name("subeplay-wg-stack".to_string())
            .spawn(move || {
                run_wg_event_loop(
                    cfg_clone,
                    udp,
                    tunn,
                    cmd_rx,
                    hs_tx,
                    stop_clone,
                    rx_clone,
                    tx_clone,
                );
            })
            .map_err(|e| format!("Failed to spawn WireGuard worker thread: {e}"))?;

        // Wait up to 6 seconds for verified WireGuard Noise handshake completion.
        match hs_rx.recv_timeout(Duration::from_secs(7)) {
            Ok(Ok(())) => Ok(Arc::new(Self {
                cmd_tx,
                stop_flag,
                rx_bytes,
                tx_bytes,
                worker: std::sync::Mutex::new(Some(worker)),
            })),
            Ok(Err(e)) => {
                stop_flag.store(true, Ordering::SeqCst);
                let _ = worker.join();
                Err(e)
            }
            Err(_) => {
                stop_flag.store(true, Ordering::SeqCst);
                let _ = worker.join();
                Err(format!(
                    "WireGuard handshake timed out connecting to {}",
                    config.endpoint
                ))
            }
        }
    }

    pub fn attach_stream(&self, cmd: AttachStreamCmd) -> Result<(), String> {
        self.cmd_tx
            .send(cmd)
            .map_err(|_| "WireGuard tunnel is closed".to_string())
    }

    pub fn traffic_bytes(&self) -> (u64, u64) {
        (
            self.rx_bytes.load(Ordering::Relaxed),
            self.tx_bytes.load(Ordering::Relaxed),
        )
    }

    pub fn shutdown(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.worker.lock() {
            if let Some(h) = guard.take() {
                let _ = h.join();
            }
        }
    }
}

impl Drop for WgTunnel {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_wg_event_loop(
    config: WireGuardConfig,
    udp: UdpSocket,
    mut tunn: Tunn,
    cmd_rx: Receiver<AttachStreamCmd>,
    hs_tx: Sender<Result<(), String>>,
    stop_flag: Arc<AtomicBool>,
    rx_bytes: Arc<AtomicU64>,
    tx_bytes: Arc<AtomicU64>,
) {
    let start_time = Instant::now();
    let now_smol = || SmolInstant::from_millis(start_time.elapsed().as_millis() as i64);

    let mut device = WgVirtualDevice::new(config.mtu as usize);
    let mut iface_cfg = IfaceConfig::new(HardwareAddress::Ip);
    iface_cfg.random_seed = security::random_u64();

    let mut iface = Interface::new(iface_cfg, &mut device, now_smol());
    iface.update_ip_addrs(|addrs| {
        if let Some((v4, prefix)) = config.address_v4 {
            let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(v4), prefix));
        }
        if let Some((v6, prefix)) = config.address_v6 {
            let _ = addrs.push(IpCidr::new(IpAddress::Ipv6(v6), prefix));
        }
    });

    if config.address_v4.is_some() {
        let _ = iface
            .routes_mut()
            .add_default_ipv4_route(Ipv4Address::new(0, 0, 0, 1));
    }
    if config.address_v6.is_some() {
        let _ = iface
            .routes_mut()
            .add_default_ipv6_route(Ipv6Address::new(0, 0, 0, 0, 0, 0, 0, 1));
    }

    // Configure smoltcp in-tunnel DNS socket using the WireGuard [Interface] DNS servers.
    let mut dns_servers: Vec<IpAddress> = config
        .dns
        .iter()
        .filter_map(|ip| match ip {
            IpAddr::V4(v4) if config.address_v4.is_some() => Some(IpAddress::Ipv4(*v4)),
            IpAddr::V6(v6) if config.address_v6.is_some() => Some(IpAddress::Ipv6(*v6)),
            _ => None,
        })
        .collect();
    if dns_servers.is_empty() && config.address_v4.is_some() {
        dns_servers.push(IpAddress::Ipv4(Ipv4Address::new(1, 1, 1, 1)));
    }

    let mut sockets = SocketSet::new(vec![]);
    let dns_queries: Vec<Option<dns::DnsQuery>> = (0..MAX_DNS_QUERIES).map(|_| None).collect();
    let dns_socket = dns::Socket::new(&dns_servers, dns_queries);
    let dns_handle = sockets.add(dns_socket);

    let mut udp_buf = vec![0u8; 65536];
    let mut wg_buf = vec![0u8; 65536];

    // Send initial WireGuard handshake immediately.
    if let TunnResult::WriteToNetwork(pkt) = tunn.format_handshake_initiation(&mut wg_buf, false) {
        let _ = udp.send(pkt);
    }

    let mut handshake_reported = false;
    let handshake_deadline = Instant::now() + Duration::from_secs(6);
    let mut last_timer_tick = Instant::now();
    let mut next_ephemeral_port: u16 = 40000 + (security::random_u64() % 15000) as u16;
    let mut used_ports: HashSet<u16> = HashSet::new();
    let mut streams: Vec<ActiveStream> = Vec::new();
    let mut io_scratch = [0u8; 16384];

    while !stop_flag.load(Ordering::Relaxed) {
        let mut did_work = false;

        // 1. Drain incoming encrypted WireGuard UDP packets (bounded per tick so smoltcp is never starved).
        for _ in 0..MAX_UDP_PKTS_PER_TICK {
            match udp.recv(&mut udp_buf) {
                Ok(n) if n > 0 => {
                    did_work = true;
                    let mut result = tunn.decapsulate(None, &udp_buf[..n], &mut wg_buf);
                    loop {
                        match result {
                            TunnResult::WriteToNetwork(resp) => {
                                let _ = udp.send(resp);
                                // Flush any queued packets after handshake response.
                                result = tunn.decapsulate(None, &[], &mut wg_buf);
                            }
                            TunnResult::WriteToTunnelV4(ip_pkt, _)
                            | TunnResult::WriteToTunnelV6(ip_pkt, _) => {
                                if device.rx_queue.len() < MAX_RX_QUEUE_PKTS {
                                    device.rx_queue.push_back(ip_pkt.to_vec());
                                }
                                break;
                            }
                            TunnResult::Done | TunnResult::Err(_) => break,
                        }
                    }
                }
                Ok(_) => break,
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        // 2. Check handshake state & update traffic stats.
        let (hs_time, tx_total, rx_total, _, _) = tunn.stats();
        rx_bytes.store(rx_total as u64, Ordering::Relaxed);
        tx_bytes.store(tx_total as u64, Ordering::Relaxed);

        if !handshake_reported {
            if hs_time.is_some() {
                handshake_reported = true;
                let _ = hs_tx.send(Ok(()));
            } else if Instant::now() > handshake_deadline {
                let _ = hs_tx.send(Err(format!(
                    "WireGuard handshake timed out for {} (check endpoint/keys/firewall)",
                    config.endpoint
                )));
                break;
            }
        }

        // 3. Periodic boringtun timers (rekeying, handshake retries, persistent keepalive).
        if last_timer_tick.elapsed() >= Duration::from_millis(250) {
            last_timer_tick = Instant::now();
            if let TunnResult::WriteToNetwork(pkt) = tunn.update_timers(&mut wg_buf) {
                let _ = udp.send(pkt);
            }
        }

        // 4. Accept newly attached proxy streams from the local HTTP proxy bridge.
        while let Ok(cmd) = cmd_rx.try_recv() {
            did_work = true;
            if streams.len() >= MAX_ACTIVE_STREAMS {
                let mut c = cmd.client;
                let _ = c.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n");
                continue;
            }
            let _ = cmd.client.set_nonblocking(true);
            let _ = cmd.client.set_nodelay(true);

            let initial_queue: VecDeque<u8> = cmd.initial_payload.into();

            if let Ok(ip) = cmd.host.parse::<IpAddr>() {
                if let Some((handle, local_port)) = open_tcp_socket(
                    &mut iface,
                    &mut sockets,
                    ip,
                    cmd.port,
                    &mut next_ephemeral_port,
                    &mut used_ports,
                ) {
                    streams.push(ActiveStream {
                        host: cmd.host,
                        port: cmd.port,
                        client: cmd.client,
                        send_connect_ok: cmd.send_connect_ok,
                        to_remote: initial_queue,
                        to_client: VecDeque::new(),
                        client_eof: false,
                        phase: ConnPhase::Connecting {
                            handle,
                            local_port,
                            started_at: Instant::now(),
                        },
                    });
                } else {
                    let mut c = cmd.client;
                    let _ = c.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                }
            } else {
                // Resolve domain inside the encrypted WireGuard tunnel.
                let qtype = if config.address_v4.is_some() {
                    DnsQueryType::A
                } else {
                    DnsQueryType::Aaaa
                };
                let dns_sock = sockets.get_mut::<dns::Socket>(dns_handle);
                match dns_sock.start_query(iface.context(), &cmd.host, qtype) {
                    Ok(query) => {
                        streams.push(ActiveStream {
                            host: cmd.host,
                            port: cmd.port,
                            client: cmd.client,
                            send_connect_ok: cmd.send_connect_ok,
                            to_remote: initial_queue,
                            to_client: VecDeque::new(),
                            client_eof: false,
                            phase: ConnPhase::ResolvingDns {
                                query,
                                tried_v6: qtype == DnsQueryType::Aaaa,
                                started_at: Instant::now(),
                            },
                        });
                    }
                    Err(_) => {
                        let mut c = cmd.client;
                        let _ = c.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                    }
                }
            }
        }

        // 5. Poll smoltcp network stack.
        let _ = iface.poll(now_smol(), &mut device, &mut sockets);

        // 6. Pump DNS resolutions, TCP connect transitions, and bidirectional data relay.
        let mut idx = 0;
        while idx < streams.len() {
            let mut drop_stream = false;
            let mut remove_handle: Option<SocketHandle> = None;
            let mut release_port: Option<u16> = None;

            match streams[idx].phase {
                ConnPhase::ResolvingDns {
                    query,
                    tried_v6,
                    started_at,
                } => {
                    let dns_sock = sockets.get_mut::<dns::Socket>(dns_handle);
                    match dns_sock.get_query_result(query) {
                        Ok(addrs) => {
                            if let Some(&first_ip) = addrs.first() {
                                let std_ip = smol_to_std_ip(first_ip);
                                let port = streams[idx].port;
                                if let Some((handle, local_port)) = open_tcp_socket(
                                    &mut iface,
                                    &mut sockets,
                                    std_ip,
                                    port,
                                    &mut next_ephemeral_port,
                                    &mut used_ports,
                                ) {
                                    streams[idx].phase = ConnPhase::Connecting {
                                        handle,
                                        local_port,
                                        started_at: Instant::now(),
                                    };
                                    did_work = true;
                                } else {
                                    let _ = streams[idx]
                                        .client
                                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                                    drop_stream = true;
                                }
                            } else {
                                let _ = streams[idx]
                                    .client
                                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                                drop_stream = true;
                            }
                        }
                        Err(dns::GetQueryResultError::Pending) => {
                            if started_at.elapsed() > Duration::from_secs(8) {
                                dns_sock.cancel_query(query);
                                let _ = streams[idx]
                                    .client
                                    .write_all(b"HTTP/1.1 504 Gateway Timeout\r\n\r\n");
                                drop_stream = true;
                            }
                        }
                        Err(dns::GetQueryResultError::Failed) => {
                            if !tried_v6 && config.address_v6.is_some() {
                                let host = streams[idx].host.clone();
                                if let Ok(q2) =
                                    dns_sock.start_query(iface.context(), &host, DnsQueryType::Aaaa)
                                {
                                    streams[idx].phase = ConnPhase::ResolvingDns {
                                        query: q2,
                                        tried_v6: true,
                                        started_at: Instant::now(),
                                    };
                                } else {
                                    let _ = streams[idx]
                                        .client
                                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                                    drop_stream = true;
                                }
                            } else {
                                let _ = streams[idx]
                                    .client
                                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                                drop_stream = true;
                            }
                        }
                    }
                }
                ConnPhase::Connecting {
                    handle,
                    local_port,
                    started_at,
                } => {
                    let sock = sockets.get_mut::<tcp::Socket>(handle);
                    if sock.may_send() && sock.may_recv() {
                        if streams[idx].send_connect_ok {
                            streams[idx]
                                .to_client
                                .extend(b"HTTP/1.1 200 Connection Established\r\n\r\n");
                        }
                        streams[idx].phase = ConnPhase::Active { handle, local_port };
                        did_work = true;
                    } else if !sock.is_open() || started_at.elapsed() > Duration::from_secs(12) {
                        sock.abort();
                        let _ = streams[idx]
                            .client
                            .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n");
                        remove_handle = Some(handle);
                        release_port = Some(local_port);
                        drop_stream = true;
                    }
                }
                ConnPhase::Active { handle, local_port } => {
                    let st = &mut streams[idx];
                    let sock = sockets.get_mut::<tcp::Socket>(handle);

                    // Client TCP -> to_remote buffer
                    if !st.client_eof && st.to_remote.len() < TCP_TX_BUF {
                        match st.client.read(&mut io_scratch) {
                            Ok(0) => {
                                st.client_eof = true;
                                did_work = true;
                            }
                            Ok(n) => {
                                st.to_remote.extend(&io_scratch[..n]);
                                did_work = true;
                            }
                            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {}
                            Err(_) => {
                                st.client_eof = true;
                                sock.abort();
                                remove_handle = Some(handle);
                                release_port = Some(local_port);
                                drop_stream = true;
                            }
                        }
                    }

                    // to_remote -> smoltcp TCP socket
                    if !drop_stream && sock.can_send() && !st.to_remote.is_empty() {
                        let (front, _) = st.to_remote.as_slices();
                        if let Ok(sent) = sock.send_slice(front) {
                            if sent > 0 {
                                st.to_remote.drain(..sent);
                                did_work = true;
                            }
                        }
                    }
                    if !drop_stream && st.client_eof && st.to_remote.is_empty() && sock.can_send() {
                        sock.close();
                    }

                    // smoltcp TCP socket -> to_client buffer
                    if !drop_stream && sock.can_recv() && st.to_client.len() < TCP_RX_BUF {
                        if let Ok(n) = sock.recv_slice(&mut io_scratch) {
                            if n > 0 {
                                st.to_client.extend(&io_scratch[..n]);
                                did_work = true;
                            }
                        }
                    }

                    // to_client buffer -> client TCP
                    if !drop_stream && !st.to_client.is_empty() {
                        let (front, _) = st.to_client.as_slices();
                        match st.client.write(front) {
                            Ok(0) => {
                                sock.abort();
                                remove_handle = Some(handle);
                                release_port = Some(local_port);
                                drop_stream = true;
                            }
                            Ok(n) => {
                                st.to_client.drain(..n);
                                did_work = true;
                            }
                            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {}
                            Err(_) => {
                                sock.abort();
                                remove_handle = Some(handle);
                                release_port = Some(local_port);
                                drop_stream = true;
                            }
                        }
                    }

                    // Clean up once remote side finished and all buffered bytes flushed to client.
                    if !drop_stream && !sock.may_recv() && st.to_client.is_empty() {
                        let _ = st.client.shutdown(std::net::Shutdown::Write);
                        if !sock.is_active() || st.client_eof {
                            sock.close();
                            remove_handle = Some(handle);
                            release_port = Some(local_port);
                            drop_stream = true;
                        }
                    }
                }
            }

            if drop_stream {
                if let Some(h) = remove_handle {
                    sockets.remove(h);
                }
                if let Some(p) = release_port {
                    used_ports.remove(&p);
                }
                streams.swap_remove(idx);
            } else {
                idx += 1;
            }
        }

        // 7. Poll smoltcp again so newly written data generates TX IP packets immediately.
        if did_work {
            let _ = iface.poll(now_smol(), &mut device, &mut sockets);
        }

        // 8. Encrypt smoltcp TX IP packets via boringtun -> send over UDP.
        while let Some(ip_pkt) = device.tx_queue.pop_front() {
            did_work = true;
            if let TunnResult::WriteToNetwork(enc) = tunn.encapsulate(&ip_pkt, &mut wg_buf) {
                let _ = udp.send(enc);
            }
        }

        if !did_work {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn open_tcp_socket(
    iface: &mut Interface,
    sockets: &mut SocketSet<'_>,
    ip: IpAddr,
    port: u16,
    next_port: &mut u16,
    used_ports: &mut HashSet<u16>,
) -> Option<(SocketHandle, u16)> {
    let mut chosen = None;
    for _ in 0..20_000 {
        let cand = *next_port;
        *next_port = if *next_port >= 60000 { 40000 } else { *next_port + 1 };
        if !used_ports.contains(&cand) {
            chosen = Some(cand);
            break;
        }
    }
    let local_port = chosen?;

    let rx = tcp::SocketBuffer::new(vec![0u8; TCP_RX_BUF]);
    let tx = tcp::SocketBuffer::new(vec![0u8; TCP_TX_BUF]);
    let mut sock = tcp::Socket::new(rx, tx);
    sock.set_nagle_enabled(false);
    sock.set_keep_alive(Some(smoltcp::time::Duration::from_secs(20)));

    let remote_ip = match ip {
        IpAddr::V4(v4) => IpAddress::Ipv4(v4),
        IpAddr::V6(v6) => IpAddress::Ipv6(v6),
    };

    if sock.connect(iface.context(), (remote_ip, port), local_port).is_ok() {
        used_ports.insert(local_port);
        Some((sockets.add(sock), local_port))
    } else {
        None
    }
}

fn smol_to_std_ip(ip: IpAddress) -> IpAddr {
    match ip {
        IpAddress::Ipv4(v4) => IpAddr::V4(v4),
        IpAddress::Ipv6(v6) => IpAddr::V6(v6),
    }
}
