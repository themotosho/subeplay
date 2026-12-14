use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WireGuardConfig {
    pub private_key: String,
    pub address_v4: Option<(Ipv4Addr, u8)>,
    pub address_v6: Option<(Ipv6Addr, u8)>,
    pub dns: Vec<IpAddr>,
    pub mtu: u16,
    pub peer_public_key: String,
    pub preshared_key: Option<String>,
    pub endpoint: String,
    pub allowed_ips: String,
    pub persistent_keepalive: Option<u16>,
}

impl fmt::Debug for WireGuardConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WireGuardConfig")
            .field("private_key", &"<redacted>")
            .field("address_v4", &self.address_v4)
            .field("address_v6", &self.address_v6)
            .field("dns", &self.dns)
            .field("mtu", &self.mtu)
            .field("peer_public_key", &self.peer_public_key)
            .field(
                "preshared_key",
                &self.preshared_key.as_ref().map(|_| "<redacted>"),
            )
            .field("endpoint", &self.endpoint)
            .field("allowed_ips", &self.allowed_ips)
            .field("persistent_keepalive", &self.persistent_keepalive)
            .finish()
    }
}

impl WireGuardConfig {
    pub fn parse(text: &str) -> Result<Self, String> {
        #[derive(PartialEq, Eq)]
        enum Section {
            None,
            Interface,
            Peer,
        }

        let mut section = Section::None;
        let mut private_key: Option<String> = None;
        let mut address_v4: Option<(Ipv4Addr, u8)> = None;
        let mut address_v6: Option<(Ipv6Addr, u8)> = None;
        let mut dns: Vec<IpAddr> = Vec::new();
        let mut mtu: u16 = 1280;
        let mut peer_public_key: Option<String> = None;
        let mut preshared_key: Option<String> = None;
        let mut endpoint: Option<String> = None;
        let mut allowed_ips = String::from("0.0.0.0/0, ::/0");
        let mut persistent_keepalive: Option<u16> = Some(25);

        for raw_line in text.lines() {
            // Strip inline `#` or `;` comments.
            let line = raw_line
                .split('#')
                .next()
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("")
                .trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let sec = line[1..line.len() - 1].trim().to_ascii_lowercase();
                section = match sec.as_str() {
                    "interface" => Section::Interface,
                    "peer" => Section::Peer,
                    _ => Section::None,
                };
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();

            match section {
                Section::Interface => match key.as_str() {
                    "privatekey" => private_key = Some(val.to_string()),
                    "address" => {
                        for item in val.split(',') {
                            let item = item.trim();
                            if item.is_empty() {
                                continue;
                            }
                            let (ip_str, prefix_opt) = match item.split_once('/') {
                                Some((a, b)) => (a.trim(), Some(b.trim())),
                                None => (item, None),
                            };
                            if let Ok(ip) = ip_str.parse::<IpAddr>() {
                                match ip {
                                    IpAddr::V4(v4) => {
                                        let prefix = prefix_opt
                                            .and_then(|p| p.parse::<u8>().ok())
                                            .unwrap_or(32)
                                            .min(32);
                                        if address_v4.is_none() {
                                            address_v4 = Some((v4, prefix));
                                        }
                                    }
                                    IpAddr::V6(v6) => {
                                        let prefix = prefix_opt
                                            .and_then(|p| p.parse::<u8>().ok())
                                            .unwrap_or(128)
                                            .min(128);
                                        if address_v6.is_none() {
                                            address_v6 = Some((v6, prefix));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    "dns" => {
                        for item in val.split(',') {
                            if let Ok(ip) = item.trim().parse::<IpAddr>() {
                                dns.push(ip);
                            }
                        }
                    }
                    "mtu" => {
                        if let Ok(m) = val.parse::<u16>() {
                            mtu = m.clamp(576, 1500);
                        }
                    }
                    _ => {}
                },
                Section::Peer => match key.as_str() {
                    "publickey" => peer_public_key = Some(val.to_string()),
                    "presharedkey" => {
                        if !val.is_empty() {
                            preshared_key = Some(val.to_string());
                        }
                    }
                    "endpoint" => endpoint = Some(val.to_string()),
                    "allowedips" => allowed_ips = val.to_string(),
                    "persistentkeepalive" => {
                        if let Ok(secs) = val.parse::<u16>() {
                            persistent_keepalive = if secs == 0 { None } else { Some(secs) };
                        }
                    }
                    _ => {}
                },
                Section::None => {}
            }
        }

        let private_key =
            private_key.ok_or_else(|| "Missing [Interface] PrivateKey".to_string())?;
        let peer_public_key =
            peer_public_key.ok_or_else(|| "Missing [Peer] PublicKey".to_string())?;
        let endpoint = endpoint.ok_or_else(|| "Missing [Peer] Endpoint".to_string())?;

        // Validate base64 32-byte keys up front.
        decode_key_32(&private_key).map_err(|e| format!("Invalid PrivateKey: {e}"))?;
        decode_key_32(&peer_public_key).map_err(|e| format!("Invalid PublicKey: {e}"))?;
        if let Some(ref psk) = preshared_key {
            decode_key_32(psk).map_err(|e| format!("Invalid PresharedKey: {e}"))?;
        }

        if address_v4.is_none() && address_v6.is_none() {
            return Err("Missing [Interface] Address (IPv4 or IPv6)".to_string());
        }
        validate_endpoint(&endpoint)?;

        if dns.is_empty() {
            dns.push(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)));
            dns.push(IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)));
        }

        Ok(Self {
            private_key,
            address_v4,
            address_v6,
            dns,
            mtu,
            peer_public_key,
            preshared_key,
            endpoint,
            allowed_ips,
            persistent_keepalive,
        })
    }

    pub fn private_key_bytes(&self) -> Result<[u8; 32], String> {
        decode_key_32(&self.private_key)
    }

    pub fn peer_public_key_bytes(&self) -> Result<[u8; 32], String> {
        decode_key_32(&self.peer_public_key)
    }

    pub fn preshared_key_bytes(&self) -> Result<Option<[u8; 32]>, String> {
        match &self.preshared_key {
            Some(k) => decode_key_32(k).map(Some),
            None => Ok(None),
        }
    }
}

pub fn decode_key_32(b64: &str) -> Result<[u8; 32], String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("base64 error: {e}"))?;
    if bytes.len() != 32 {
        return Err(format!("expected 32 bytes, got {}", bytes.len()));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    Ok(arr)
}

fn validate_endpoint(endpoint: &str) -> Result<(), String> {
    let ep = endpoint.trim();
    if ep.is_empty() || ep.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Invalid [Peer] Endpoint (contains whitespace or control characters)".to_string());
    }
    let (host, port_str) = if let Some(rest) = ep.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| "Invalid IPv6 [Peer] Endpoint (missing ']')".to_string())?;
        let host = &rest[..end];
        let port = rest[end + 1..]
            .strip_prefix(':')
            .ok_or_else(|| "Invalid [Peer] Endpoint (expected [ipv6]:port)".to_string())?;
        (host, port)
    } else {
        ep.rsplit_once(':')
            .ok_or_else(|| "Invalid [Peer] Endpoint (expected host:port)".to_string())?
    };
    let port: u16 = port_str
        .parse()
        .map_err(|_| "Invalid [Peer] Endpoint port".to_string())?;
    if host.is_empty() || port == 0 {
        return Err("Invalid [Peer] Endpoint (host and port 1-65535 required)".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_wireguard_conf() {
        let key_a = base64::engine::general_purpose::STANDARD.encode([1u8; 32]);
        let key_b = base64::engine::general_purpose::STANDARD.encode([2u8; 32]);
        let psk = base64::engine::general_purpose::STANDARD.encode([3u8; 32]);

        let conf = format!(
            r#"
# Mullvad / Proton style WireGuard config
[Interface]
PrivateKey = {key_a}
Address = 10.64.0.2/32, fc00:bbbb::2/128
DNS = 10.64.0.1, 1.1.1.1
MTU = 1380

[Peer]
PublicKey = {key_b}
PresharedKey = {psk}
Endpoint = 198.51.100.10:51820
AllowedIPs = 0.0.0.0/0, ::/0
PersistentKeepalive = 25
"#
        );

        let parsed = WireGuardConfig::parse(&conf).expect("should parse valid WireGuard conf");
        assert_eq!(parsed.address_v4, Some((Ipv4Addr::new(10, 64, 0, 2), 32)));
        assert!(parsed.address_v6.is_some());
        assert_eq!(parsed.mtu, 1380);
        assert_eq!(parsed.endpoint, "198.51.100.10:51820");
        assert_eq!(parsed.persistent_keepalive, Some(25));
        assert_eq!(parsed.dns.len(), 2);
        assert!(parsed.preshared_key_bytes().unwrap().is_some());
    }

    #[test]
    fn rejects_missing_fields() {
        assert!(WireGuardConfig::parse("[Interface]\nAddress = 10.0.0.2/32\n").is_err());
    }

    #[test]
    fn redacts_private_and_preshared_keys_in_debug() {
        let key_a = base64::engine::general_purpose::STANDARD.encode([0xABu8; 32]);
        let key_b = base64::engine::general_purpose::STANDARD.encode([0xCDu8; 32]);
        let psk = base64::engine::general_purpose::STANDARD.encode([0xEFu8; 32]);
        let conf = format!(
            "[Interface]\nPrivateKey = {key_a}\nAddress = 10.0.0.2/32\n[Peer]\nPublicKey = {key_b}\nPresharedKey = {psk}\nEndpoint = 198.51.100.10:51820\n"
        );
        let parsed = WireGuardConfig::parse(&conf).unwrap();
        let dbg = format!("{parsed:?}");
        assert!(!dbg.contains(&key_a));
        assert!(!dbg.contains(&psk));
        assert!(dbg.contains("<redacted>"));
    }
}
