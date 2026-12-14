pub mod expressvpn;
pub mod proxy_bridge;
pub mod wireguard;
pub mod wireguard_conf;

use std::fmt;
use std::io::Read;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui;
use serde::{Deserialize, Serialize};

pub use expressvpn::{ExpressConnectionState, ExpressLiveStatus, VpnRegion, EXPRESS_PROTOCOLS};
use proxy_bridge::{LocalProxyBridge, ProxyUpstream};
use wireguard::WgTunnel;
pub use wireguard_conf::WireGuardConfig;

const MAX_IP_CHECK_BYTES: u64 = 64 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub enum VpnProfileKind {
    WireGuard(WireGuardConfig),
    Socks5 {
        host: String,
        port: u16,
        username: String,
        password: String,
    },
    HttpProxy {
        host: String,
        port: u16,
        username: String,
        password: String,
    },
}

impl fmt::Debug for VpnProfileKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WireGuard(cfg) => f.debug_tuple("WireGuard").field(cfg).finish(),
            Self::Socks5 {
                host,
                port,
                username,
                ..
            } => f
                .debug_struct("Socks5")
                .field("host", host)
                .field("port", port)
                .field("username", username)
                .field("password", &"<redacted>")
                .finish(),
            Self::HttpProxy {
                host,
                port,
                username,
                ..
            } => f
                .debug_struct("HttpProxy")
                .field("host", host)
                .field("port", port)
                .field("username", username)
                .field("password", &"<redacted>")
                .finish(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VpnProfile {
    pub id: String,
    pub name: String,
    pub kind: VpnProfileKind,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub city: Option<String>,
}

impl VpnProfile {
    pub fn new_wireguard(name: String, config: WireGuardConfig) -> Self {
        Self {
            id: generate_profile_id(&name),
            name,
            kind: VpnProfileKind::WireGuard(config),
            country: None,
            state: None,
            city: None,
        }
    }

    pub fn new_socks5(
        name: String,
        host: String,
        port: u16,
        username: String,
        password: String,
    ) -> Self {
        Self {
            id: generate_profile_id(&name),
            name,
            kind: VpnProfileKind::Socks5 {
                host: host.trim().to_string(),
                port,
                username: username.trim().to_string(),
                password,
            },
            country: None,
            state: None,
            city: None,
        }
    }

    pub fn new_http_proxy(
        name: String,
        host: String,
        port: u16,
        username: String,
        password: String,
    ) -> Self {
        Self {
            id: generate_profile_id(&name),
            name,
            kind: VpnProfileKind::HttpProxy {
                host: host.trim().to_string(),
                port,
                username: username.trim().to_string(),
                password,
            },
            country: None,
            state: None,
            city: None,
        }
    }

    pub fn with_location(
        mut self,
        country: Option<String>,
        state: Option<String>,
        city: Option<String>,
    ) -> Self {
        self.country = country.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        self.state = state.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        self.city = city.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        self
    }

    pub fn location_label(&self) -> Option<String> {
        let parts: Vec<&str> = [
            self.city.as_deref(),
            self.state.as_deref(),
            self.country.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(", "))
        }
    }

    pub fn badge(&self) -> &'static str {
        match self.kind {
            VpnProfileKind::WireGuard(_) => "WG",
            VpnProfileKind::Socks5 { .. } => "SOCKS5",
            VpnProfileKind::HttpProxy { .. } => "HTTP",
        }
    }

    pub fn endpoint_summary(&self) -> String {
        match &self.kind {
            VpnProfileKind::WireGuard(cfg) => cfg.endpoint.clone(),
            VpnProfileKind::Socks5 { host, port, .. }
            | VpnProfileKind::HttpProxy { host, port, .. } => format!("{host}:{port}"),
        }
    }
}

fn generate_profile_id(seed: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in seed.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("vpn-{:x}-{:x}", nanos as u64, hash)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VpnSettings {
    #[serde(default)]
    pub profiles: Vec<VpnProfile>,
    #[serde(default)]
    pub last_profile_id: Option<String>,
    #[serde(default)]
    pub kill_switch: bool,
    #[serde(default)]
    pub favorite_regions: Vec<String>,
    #[serde(default)]
    pub recent_regions: Vec<String>,
    #[serde(default)]
    pub last_country: Option<String>,
    #[serde(default)]
    pub last_state: Option<String>,
    #[serde(default)]
    pub last_region_id: Option<String>,
}

impl VpnSettings {
    pub fn record_recent_region(&mut self, region_id: &str) {
        let id = region_id.trim().to_string();
        if id.is_empty() {
            return;
        }
        self.recent_regions.retain(|r| r != &id);
        self.recent_regions.insert(0, id);
        self.recent_regions.truncate(8);
    }

    pub fn toggle_favorite_region(&mut self, region_id: &str) -> bool {
        if let Some(pos) = self.favorite_regions.iter().position(|r| r == region_id) {
            self.favorite_regions.remove(pos);
            false
        } else {
            self.favorite_regions.push(region_id.to_string());
            true
        }
    }

    pub fn is_favorite_region(&self, region_id: &str) -> bool {
        self.favorite_regions.iter().any(|r| r == region_id)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum VpnBackend {
    ExpressVpn {
        region_id: String,
        protocol: String,
    },
    LocalProxy {
        profile_id: String,
        local_proxy_url: String,
        display_addr: String,
    },
}

impl fmt::Debug for VpnBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExpressVpn {
                region_id,
                protocol,
            } => f
                .debug_struct("ExpressVpn")
                .field("region_id", region_id)
                .field("protocol", protocol)
                .finish(),
            Self::LocalProxy {
                profile_id,
                display_addr,
                ..
            } => f
                .debug_struct("LocalProxy")
                .field("profile_id", profile_id)
                .field("display_addr", display_addr)
                .field("local_proxy_url", &"<redacted>")
                .finish(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum VpnStatus {
    Disconnected,
    Connecting {
        target_id: String,
        display_name: String,
        is_expressvpn: bool,
    },
    Disconnecting {
        display_name: String,
    },
    Connected {
        backend: VpnBackend,
        display_name: String,
        compact_label: String,
        external_ip: Option<String>,
        external_location: Option<String>,
        checking_ip: bool,
    },
    Error {
        display_name: String,
        message: String,
    },
}

enum VpnEvent {
    LocalConnectOk {
        generation: u64,
        profile_id: String,
        display_name: String,
        compact_label: String,
        bridge: LocalProxyBridge,
    },
    LocalConnectErr {
        generation: u64,
        display_name: String,
        message: String,
    },
    ExpressCatalogLoaded {
        regions: Result<(Vec<VpnRegion>, Option<String>), String>,
        live: Option<ExpressLiveStatus>,
    },
    ExpressConnectOk {
        generation: u64,
        region_id: String,
        status: ExpressLiveStatus,
    },
    ExpressConnectErr {
        generation: u64,
        display_name: String,
        message: String,
    },
    ExpressDisconnected {
        generation: u64,
        result: Result<(), String>,
    },
    ExpressProtocolUpdated {
        result: Result<String, String>,
    },
    IpChecked {
        generation: u64,
        ip: Option<String>,
        location: Option<String>,
    },
}

pub enum VpnStateUpdate {
    Connected {
        display_name: String,
        proxy_url: Option<String>,
        express_region_id: Option<String>,
    },
    Disconnected {
        message: String,
    },
    Error(String),
    ProtocolChanged(String),
}

pub struct VpnManager {
    pub status: VpnStatus,
    pub express_bin: Option<PathBuf>,
    pub express_regions: Vec<VpnRegion>,
    pub express_smart_target: Option<String>,
    pub express_protocol: String,
    pub express_loading: bool,
    pub express_catalog_error: Option<String>,
    bridge: Option<LocalProxyBridge>,
    generation: u64,
    tx: Sender<VpnEvent>,
    rx: Receiver<VpnEvent>,
}

impl VpnManager {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let express_bin = expressvpn::find_expressvpnctl();
        Self {
            status: VpnStatus::Disconnected,
            express_bin,
            express_regions: Vec::new(),
            express_smart_target: None,
            express_protocol: "auto".to_string(),
            express_loading: false,
            express_catalog_error: None,
            bridge: None,
            generation: 0,
            tx,
            rx,
        }
    }

    pub fn has_expressvpn(&self) -> bool {
        self.express_bin.is_some()
    }

    pub fn refresh_expressvpn(&mut self, egui_ctx: egui::Context) {
        if self.express_bin.is_none() {
            self.express_bin = expressvpn::find_expressvpnctl();
        }
        let Some(bin) = self.express_bin.clone() else {
            self.express_loading = false;
            self.express_catalog_error = Some(
                "ExpressVPN CLI (expressvpnctl) was not found. Install ExpressVPN for macOS/Windows to pick countries, states & cities."
                    .to_string(),
            );
            return;
        };

        self.express_loading = true;
        self.express_catalog_error = None;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let regions = expressvpn::fetch_regions(&bin);
            let live = expressvpn::query_live_status(&bin).ok();
            let _ = tx.send(VpnEvent::ExpressCatalogLoaded { regions, live });
            egui_ctx.request_repaint();
        });
    }

    pub fn find_region(&self, region_id: &str) -> Option<&VpnRegion> {
        self.express_regions.iter().find(|r| r.id == region_id)
    }

    pub fn active_proxy_url(&self) -> Option<&str> {
        match &self.status {
            VpnStatus::Connected {
                backend: VpnBackend::LocalProxy { local_proxy_url, .. },
                ..
            } => Some(local_proxy_url.as_str()),
            _ => None,
        }
    }

    pub fn active_profile_id(&self) -> Option<&str> {
        match &self.status {
            VpnStatus::Connected {
                backend: VpnBackend::LocalProxy { profile_id, .. },
                ..
            } => Some(profile_id.as_str()),
            VpnStatus::Connecting {
                target_id,
                is_expressvpn: false,
                ..
            } => Some(target_id.as_str()),
            _ => None,
        }
    }

    pub fn active_express_region_id(&self) -> Option<&str> {
        match &self.status {
            VpnStatus::Connected {
                backend: VpnBackend::ExpressVpn { region_id, .. },
                ..
            } => Some(region_id.as_str()),
            VpnStatus::Connecting {
                target_id,
                is_expressvpn: true,
                ..
            } => Some(target_id.as_str()),
            _ => None,
        }
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.status, VpnStatus::Connected { .. })
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.status,
            VpnStatus::Connecting { .. }
                | VpnStatus::Disconnecting { .. }
                | VpnStatus::Connected {
                    checking_ip: true,
                    ..
                }
        ) || self.express_loading
    }

    pub fn traffic_bytes(&self) -> (u64, u64) {
        self.bridge
            .as_ref()
            .map(|b| b.traffic_bytes())
            .unwrap_or((0, 0))
    }

    pub fn connect_express_region(&mut self, region_id: String, egui_ctx: egui::Context) {
        let Some(bin) = self.express_bin.clone() else {
            self.status = VpnStatus::Error {
                display_name: region_id,
                message: "ExpressVPN CLI (expressvpnctl) is not installed.".to_string(),
            };
            return;
        };

        // Shut down any local WireGuard/proxy bridge so ExpressVPN's OS tunnel takes over cleanly.
        self.stop_local_bridge();
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;

        let display_name = self
            .find_region(&region_id)
            .map(|r| r.display_location())
            .unwrap_or_else(|| expressvpn::parse_expressvpn_region(&region_id).display_location());

        self.status = VpnStatus::Connecting {
            target_id: region_id.clone(),
            display_name: display_name.clone(),
            is_expressvpn: true,
        };

        let tx = self.tx.clone();
        std::thread::spawn(move || {
            match expressvpn::connect_region(&bin, &region_id) {
                Ok(status) => {
                    let _ = tx.send(VpnEvent::ExpressConnectOk {
                        generation: gen,
                        region_id,
                        status,
                    });
                }
                Err(message) => {
                    let _ = tx.send(VpnEvent::ExpressConnectErr {
                        generation: gen,
                        display_name,
                        message,
                    });
                }
            }
            egui_ctx.request_repaint();
        });
    }

    pub fn set_express_protocol(&mut self, protocol: String, egui_ctx: egui::Context) {
        let Some(bin) = self.express_bin.clone() else {
            return;
        };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = expressvpn::set_protocol(&bin, &protocol).map(|_| protocol);
            let _ = tx.send(VpnEvent::ExpressProtocolUpdated { result });
            egui_ctx.request_repaint();
        });
    }

    pub fn connect(&mut self, profile: VpnProfile, egui_ctx: egui::Context) {
        self.stop_local_bridge();
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;

        let profile_id = profile.id.clone();
        let display_name = match profile.location_label() {
            Some(loc) => format!("{} ({loc})", profile.name),
            None => profile.name.clone(),
        };
        let compact_label = profile
            .city
            .clone()
            .or_else(|| profile.country.clone())
            .unwrap_or_else(|| profile.name.clone());

        self.status = VpnStatus::Connecting {
            target_id: profile_id.clone(),
            display_name: display_name.clone(),
            is_expressvpn: false,
        };

        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let upstream_res: Result<ProxyUpstream, String> = match profile.kind {
                VpnProfileKind::WireGuard(cfg) => {
                    WgTunnel::connect(&cfg).map(ProxyUpstream::WireGuard)
                }
                VpnProfileKind::Socks5 {
                    host,
                    port,
                    username,
                    password,
                } => Ok(ProxyUpstream::Socks5 {
                    host,
                    port,
                    username,
                    password,
                }),
                VpnProfileKind::HttpProxy {
                    host,
                    port,
                    username,
                    password,
                } => Ok(ProxyUpstream::Http {
                    host,
                    port,
                    username,
                    password,
                }),
            };

            let result = upstream_res.and_then(LocalProxyBridge::start);
            match result {
                Ok(bridge) => {
                    let _ = tx.send(VpnEvent::LocalConnectOk {
                        generation: gen,
                        profile_id,
                        display_name,
                        compact_label,
                        bridge,
                    });
                }
                Err(message) => {
                    let _ = tx.send(VpnEvent::LocalConnectErr {
                        generation: gen,
                        display_name,
                        message,
                    });
                }
            }
            egui_ctx.request_repaint();
        });
    }

    /// Disconnect whichever VPN backend is currently active (ExpressVPN or local proxy).
    pub fn disconnect_active(&mut self, egui_ctx: egui::Context) {
        let was_express = matches!(
            self.status,
            VpnStatus::Connected {
                backend: VpnBackend::ExpressVpn { .. },
                ..
            } | VpnStatus::Connecting {
                is_expressvpn: true,
                ..
            }
        );

        self.stop_local_bridge();
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;

        if was_express {
            if let Some(bin) = self.express_bin.clone() {
                let name = match &self.status {
                    VpnStatus::Connected { display_name, .. }
                    | VpnStatus::Connecting { display_name, .. } => display_name.clone(),
                    _ => "ExpressVPN".to_string(),
                };
                self.status = VpnStatus::Disconnecting { display_name: name };
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let result = expressvpn::disconnect(&bin);
                    let _ = tx.send(VpnEvent::ExpressDisconnected {
                        generation: gen,
                        result,
                    });
                    egui_ctx.request_repaint();
                });
                return;
            }
        }

        self.status = VpnStatus::Disconnected;
    }

    /// Stop only the in-process local proxy bridge (safe to call on app exit without
    /// forcibly dropping a system-wide ExpressVPN session).
    pub fn stop_local_bridge(&mut self) {
        if let Some(bridge) = self.bridge.take() {
            bridge.shutdown();
        }
    }

    pub fn check_external_ip(&mut self, egui_ctx: egui::Context) {
        let proxy_url = match &self.status {
            VpnStatus::Connected {
                backend: VpnBackend::LocalProxy { local_proxy_url, .. },
                ..
            } => Some(local_proxy_url.clone()),
            VpnStatus::Connected {
                backend: VpnBackend::ExpressVpn { .. },
                ..
            } => None,
            _ => return,
        };

        if let VpnStatus::Connected {
            ref mut checking_ip,
            ..
        } = self.status
        {
            *checking_ip = true;
        }
        let gen = self.generation;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let (ip, location) = query_external_ip(proxy_url.as_deref());
            let _ = tx.send(VpnEvent::IpChecked {
                generation: gen,
                ip,
                location,
            });
            egui_ctx.request_repaint();
        });
    }

    pub fn poll(&mut self, egui_ctx: &egui::Context) -> Vec<VpnStateUpdate> {
        let mut updates = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                VpnEvent::ExpressCatalogLoaded { regions, live } => {
                    self.express_loading = false;
                    match regions {
                        Ok((list, smart_target)) => {
                            self.express_regions = list;
                            self.express_smart_target = smart_target;
                            self.express_catalog_error = None;
                        }
                        Err(err) => {
                            self.express_catalog_error = Some(err);
                        }
                    }

                    if let Some(live_status) = live {
                        self.express_protocol = live_status.protocol.clone();
                        if let Some(smart) = live_status.smart_region_id.clone() {
                            self.express_smart_target = Some(smart);
                        }
                        // Sync initial status if ExpressVPN is already connected and no local bridge is running.
                        if matches!(self.status, VpnStatus::Disconnected)
                            && live_status.state == ExpressConnectionState::Connected
                        {
                            let effective_id = if live_status.region_id == "smart" {
                                live_status
                                    .smart_region_id
                                    .clone()
                                    .unwrap_or_else(|| "smart".to_string())
                            } else {
                                live_status.region_id.clone()
                            };
                            let parsed = self
                                .find_region(&effective_id)
                                .cloned()
                                .unwrap_or_else(|| {
                                    expressvpn::parse_expressvpn_region(&effective_id)
                                });
                            let display_name = parsed.display_location();
                            let compact_label = parsed.compact_label();
                            self.status = VpnStatus::Connected {
                                backend: VpnBackend::ExpressVpn {
                                    region_id: effective_id.clone(),
                                    protocol: live_status.protocol.clone(),
                                },
                                display_name: display_name.clone(),
                                compact_label,
                                external_ip: live_status.vpn_ip,
                                external_location: Some(display_name.clone()),
                                checking_ip: true,
                            };
                            self.check_external_ip(egui_ctx.clone());
                            updates.push(VpnStateUpdate::Connected {
                                display_name,
                                proxy_url: None,
                                express_region_id: Some(effective_id),
                            });
                        }
                    }
                }
                VpnEvent::ExpressConnectOk {
                    generation,
                    region_id,
                    status,
                } => {
                    if generation != self.generation {
                        continue;
                    }
                    self.express_protocol = status.protocol.clone();
                    if let Some(smart) = status.smart_region_id.clone() {
                        self.express_smart_target = Some(smart);
                    }
                    let effective_id = if region_id == "smart" {
                        status
                            .smart_region_id
                            .clone()
                            .unwrap_or_else(|| "smart".to_string())
                    } else {
                        region_id.clone()
                    };
                    let parsed = self
                        .find_region(&effective_id)
                        .cloned()
                        .unwrap_or_else(|| expressvpn::parse_expressvpn_region(&effective_id));
                    let display_name = parsed.display_location();
                    let compact_label = parsed.compact_label();
                    self.status = VpnStatus::Connected {
                        backend: VpnBackend::ExpressVpn {
                            region_id: effective_id.clone(),
                            protocol: status.protocol,
                        },
                        display_name: display_name.clone(),
                        compact_label,
                        external_ip: status.vpn_ip,
                        external_location: Some(display_name.clone()),
                        checking_ip: true,
                    };
                    self.check_external_ip(egui_ctx.clone());
                    updates.push(VpnStateUpdate::Connected {
                        display_name,
                        proxy_url: None,
                        express_region_id: Some(effective_id),
                    });
                }
                VpnEvent::ExpressConnectErr {
                    generation,
                    display_name,
                    message,
                } => {
                    if generation != self.generation {
                        continue;
                    }
                    self.status = VpnStatus::Error {
                        display_name,
                        message: message.clone(),
                    };
                    updates.push(VpnStateUpdate::Error(message));
                }
                VpnEvent::ExpressDisconnected { generation, result } => {
                    if generation != self.generation {
                        continue;
                    }
                    match result {
                        Ok(()) => {
                            self.status = VpnStatus::Disconnected;
                            updates.push(VpnStateUpdate::Disconnected {
                                message: "ExpressVPN disconnected".to_string(),
                            });
                        }
                        Err(err) => {
                            self.status = VpnStatus::Error {
                                display_name: "ExpressVPN".to_string(),
                                message: err.clone(),
                            };
                            updates.push(VpnStateUpdate::Error(err));
                        }
                    }
                }
                VpnEvent::ExpressProtocolUpdated { result } => match result {
                    Ok(proto) => {
                        self.express_protocol = proto.clone();
                        updates.push(VpnStateUpdate::ProtocolChanged(proto));
                    }
                    Err(err) => {
                        updates.push(VpnStateUpdate::Error(err));
                    }
                },
                VpnEvent::LocalConnectOk {
                    generation,
                    profile_id,
                    display_name,
                    compact_label,
                    bridge,
                } => {
                    if generation != self.generation {
                        bridge.shutdown();
                        continue;
                    }
                    let local_proxy_url = bridge.proxy_url();
                    let display_addr = bridge.display_addr();
                    self.bridge = Some(bridge);
                    self.status = VpnStatus::Connected {
                        backend: VpnBackend::LocalProxy {
                            profile_id,
                            local_proxy_url: local_proxy_url.clone(),
                            display_addr,
                        },
                        display_name: display_name.clone(),
                        compact_label,
                        external_ip: None,
                        external_location: None,
                        checking_ip: true,
                    };
                    self.check_external_ip(egui_ctx.clone());
                    updates.push(VpnStateUpdate::Connected {
                        display_name,
                        proxy_url: Some(local_proxy_url),
                        express_region_id: None,
                    });
                }
                VpnEvent::LocalConnectErr {
                    generation,
                    display_name,
                    message,
                } => {
                    if generation != self.generation {
                        continue;
                    }
                    self.status = VpnStatus::Error {
                        display_name,
                        message: message.clone(),
                    };
                    updates.push(VpnStateUpdate::Error(message));
                }
                VpnEvent::IpChecked {
                    generation,
                    ip,
                    location,
                } => {
                    if generation != self.generation {
                        continue;
                    }
                    if let VpnStatus::Connected {
                        ref mut external_ip,
                        ref mut external_location,
                        ref mut checking_ip,
                        ..
                    } = self.status
                    {
                        if ip.is_some() {
                            *external_ip = ip;
                        }
                        if location.is_some() {
                            *external_location = location;
                        }
                        *checking_ip = false;
                    }
                }
            }
        }
        updates
    }
}

impl Drop for VpnManager {
    fn drop(&mut self) {
        self.stop_local_bridge();
    }
}

fn read_bounded_json(resp: ureq::Response) -> Option<serde_json::Value> {
    let mut reader = resp.into_reader();
    let mut buf = Vec::new();
    reader
        .by_ref()
        .take(MAX_IP_CHECK_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    serde_json::from_slice(&buf).ok()
}

fn parse_valid_ip(v: &serde_json::Value) -> Option<String> {
    let raw = v.get("ip").and_then(|x| x.as_str())?.trim();
    raw.parse::<IpAddr>().ok().map(|ip| ip.to_string())
}

fn query_external_ip(proxy_url: Option<&str>) -> (Option<String>, Option<String>) {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(6))
        .timeout_read(Duration::from_secs(8));

    if let Some(url) = proxy_url {
        let Ok(proxy) = ureq::Proxy::new(url) else {
            return (None, None);
        };
        builder = builder.proxy(proxy);
    }

    let agent = builder.build();

    // Primary: ipwho.is returns IP + city + region/state + country in clean JSON.
    if let Ok(resp) = agent.get("https://ipwho.is/").call() {
        if let Some(v) = read_bounded_json(resp) {
            if let Some(ip) = parse_valid_ip(&v) {
                let city = v.get("city").and_then(|x| x.as_str()).unwrap_or("").trim();
                let region = v.get("region").and_then(|x| x.as_str()).unwrap_or("").trim();
                let country = v.get("country").and_then(|x| x.as_str()).unwrap_or("").trim();
                let mut parts: Vec<&str> = Vec::new();
                if !city.is_empty() && city.len() <= 64 {
                    parts.push(city);
                }
                if !region.is_empty() && region.len() <= 64 && !region.eq_ignore_ascii_case(city) {
                    parts.push(region);
                }
                if !country.is_empty() && country.len() <= 64 {
                    parts.push(country);
                }
                let loc = if parts.is_empty() {
                    None
                } else {
                    Some(parts.join(", "))
                };
                return (Some(ip), loc);
            }
        }
    }

    // Fallback: api.ipify.org
    if let Ok(resp) = agent.get("https://api.ipify.org?format=json").call() {
        if let Some(v) = read_bounded_json(resp) {
            if let Some(ip) = parse_valid_ip(&v) {
                return (Some(ip), None);
            }
        }
    }

    (None, None)
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secrets_in_vpn_debug_output() {
        let profile = VpnProfile::new_socks5(
            "Private Proxy".to_string(),
            "proxy.example.com".to_string(),
            1080,
            "alice".to_string(),
            "super-secret-pass-999".to_string(),
        );
        let dbg = format!("{profile:?}");
        assert!(!dbg.contains("super-secret-pass-999"));
        assert!(dbg.contains("<redacted>"));

        let backend = VpnBackend::LocalProxy {
            profile_id: "p1".to_string(),
            local_proxy_url: "http://aeon:deadbeefcafebabe@127.0.0.1:41234".to_string(),
            display_addr: "127.0.0.1:41234".to_string(),
        };
        let b_dbg = format!("{backend:?}");
        assert!(!b_dbg.contains("deadbeefcafebabe"));
        assert!(b_dbg.contains("127.0.0.1:41234"));
    }
}
