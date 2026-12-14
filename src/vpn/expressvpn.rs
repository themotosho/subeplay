use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const MAX_CTL_OUTPUT_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VpnRegion {
    pub id: String,
    pub country: String,
    pub country_code: String,
    pub state: Option<String>,
    pub city: String,
}

impl VpnRegion {
    pub fn flag(&self) -> String {
        if self.id == "smart" {
            return "⚡".to_string();
        }
        country_code_to_flag(&self.country_code)
    }

    pub fn display_location(&self) -> String {
        if self.id == "smart" {
            return "Smart Location (Fastest)".to_string();
        }
        match &self.state {
            Some(st) if !st.is_empty() => {
                if self.city.eq_ignore_ascii_case(st) || self.city.starts_with(st) {
                    format!("{}, {}", self.city, self.country)
                } else {
                    format!("{}, {}, {}", self.city, st, self.country)
                }
            }
            _ => {
                if self.city.eq_ignore_ascii_case(&self.country) || self.city.is_empty() {
                    self.country.clone()
                } else {
                    format!("{}, {}", self.city, self.country)
                }
            }
        }
    }

    pub fn compact_label(&self) -> String {
        if self.id == "smart" {
            return "Smart".to_string();
        }
        let code = if self.country_code.is_empty() {
            self.country.as_str()
        } else {
            self.country_code.as_str()
        };
        if self.city.eq_ignore_ascii_case(&self.country) || self.city.is_empty() {
            self.country.clone()
        } else {
            format!("{code} · {}", self.city)
        }
    }

    pub fn matches_query(&self, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        self.id.to_lowercase().contains(query_lower)
            || self.country.to_lowercase().contains(query_lower)
            || self.country_code.to_lowercase().contains(query_lower)
            || self.city.to_lowercase().contains(query_lower)
            || self
                .state
                .as_deref()
                .is_some_and(|s| s.to_lowercase().contains(query_lower))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpressConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
    Disconnecting,
    Interrupted,
    Other(String),
}

impl ExpressConnectionState {
    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "Disconnected" => Self::Disconnected,
            "Connecting" => Self::Connecting,
            "Connected" => Self::Connected,
            "Reconnecting" | "DisconnectingToReconnect" => Self::Reconnecting,
            "Disconnecting" => Self::Disconnecting,
            "Interrupted" => Self::Interrupted,
            other => Self::Other(other.to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExpressLiveStatus {
    pub state: ExpressConnectionState,
    pub region_id: String,
    pub smart_region_id: Option<String>,
    pub vpn_ip: Option<String>,
    pub protocol: String,
}

pub const EXPRESS_PROTOCOLS: &[(&str, &str)] = &[
    ("auto", "Automatic"),
    ("wireguard", "WireGuard"),
    ("lightwayudp", "Lightway (UDP)"),
    ("lightwaytcp", "Lightway (TCP)"),
    ("openvpnudp", "OpenVPN (UDP)"),
    ("openvpntcp", "OpenVPN (TCP)"),
];

pub fn protocol_label(proto: &str) -> &'static str {
    EXPRESS_PROTOCOLS
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(proto.trim()))
        .map(|(_, label)| *label)
        .unwrap_or("Automatic")
}

pub fn is_valid_region_id(region_id: &str) -> bool {
    let s = region_id.trim();
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn is_valid_protocol(proto: &str) -> bool {
    let s = proto.trim();
    EXPRESS_PROTOCOLS
        .iter()
        .any(|(id, _)| id.eq_ignore_ascii_case(s))
}

fn is_safe_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mode = meta.permissions().mode();
            // Must be executable and must not be world-writable.
            return (mode & 0o111) != 0 && (mode & 0o002) == 0;
        }
        false
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Locate the `expressvpnctl` binary across macOS, Linux, and Windows.
pub fn find_expressvpnctl() -> Option<PathBuf> {
    let candidates: &[&str] = &[
        "/usr/local/bin/expressvpnctl",
        "/opt/homebrew/bin/expressvpnctl",
        "/Applications/ExpressVPN.app/Contents/MacOS/expressvpnctl",
        "/usr/bin/expressvpnctl",
        r"C:\Program Files (x86)\ExpressVPN\services\expressvpnctl.exe",
        r"C:\Program Files\ExpressVPN\services\expressvpnctl.exe",
    ];
    for c in candidates {
        let p = Path::new(c);
        if is_safe_executable(p) {
            return Some(p.to_path_buf());
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        let bin_name = if cfg!(windows) {
            "expressvpnctl.exe"
        } else {
            "expressvpnctl"
        };
        for dir in std::env::split_paths(&path_var) {
            if !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join(bin_name);
            if is_safe_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn run_ctl(bin: &Path, args: &[&str], timeout_secs: u32) -> Result<String, String> {
    let timeout_str = timeout_secs.to_string();
    let mut child = Command::new(bin)
        .arg("--timeout")
        .arg(&timeout_str)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to run expressvpnctl: {e}"))?;

    let stdout_handle = child.stdout.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe
                .by_ref()
                .take(MAX_CTL_OUTPUT_BYTES)
                .read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe
                .by_ref()
                .take(MAX_CTL_OUTPUT_BYTES)
                .read_to_end(&mut buf);
            buf
        })
    });

    let hard_deadline = Instant::now() + Duration::from_secs(u64::from(timeout_secs) + 5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= hard_deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("expressvpnctl command timed out".to_string());
                }
                thread::sleep(Duration::from_millis(40));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Failed waiting for expressvpnctl: {e}"));
            }
        }
    };

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    let stdout = String::from_utf8_lossy(&stdout_bytes).trim().to_string();
    let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();

    if status.success() {
        Ok(stdout)
    } else {
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("expressvpnctl exited with status {status}")
        };
        Err(detail)
    }
}

pub fn fetch_regions(bin: &Path) -> Result<(Vec<VpnRegion>, Option<String>), String> {
    let raw = run_ctl(bin, &["get", "regions"], 8)?;
    let smart_target = run_ctl(bin, &["get", "smart"], 5)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "Unknown");

    let mut regions: Vec<VpnRegion> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(parse_expressvpn_region)
        .collect();

    sort_regions(&mut regions);
    Ok((regions, smart_target))
}

pub fn query_live_status(bin: &Path) -> Result<ExpressLiveStatus, String> {
    let state_raw = run_ctl(bin, &["get", "connectionstate"], 6)?;
    let state = ExpressConnectionState::parse(&state_raw);
    let region_id = run_ctl(bin, &["get", "region"], 5)
        .unwrap_or_else(|_| "smart".to_string());
    let smart_region_id = run_ctl(bin, &["get", "smart"], 5)
        .ok()
        .filter(|s| !s.is_empty() && s != "Unknown");
    let vpn_ip = run_ctl(bin, &["get", "vpnip"], 5)
        .ok()
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"));
    let protocol = run_ctl(bin, &["get", "protocol"], 5)
        .unwrap_or_else(|_| "auto".to_string());

    Ok(ExpressLiveStatus {
        state,
        region_id,
        smart_region_id,
        vpn_ip,
        protocol,
    })
}

pub fn connect_region(bin: &Path, region_id: &str) -> Result<ExpressLiveStatus, String> {
    let region_id = region_id.trim();
    if !is_valid_region_id(region_id) {
        return Err("Invalid ExpressVPN region identifier".to_string());
    }
    let first_try = run_ctl(bin, &["connect", region_id], 25);
    if let Err(err) = first_try {
        let lower = err.to_lowercase();
        if lower.contains("background") || lower.contains("gui") || lower.contains("inactive") {
            let _ = run_ctl(bin, &["background", "enable"], 8);
            run_ctl(bin, &["connect", region_id], 25)?;
        } else {
            return Err(err);
        }
    }

    // Poll until ExpressVPN reports Connected (or timeout / failure).
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let status = query_live_status(bin)?;
        match status.state {
            ExpressConnectionState::Connected => return Ok(status),
            ExpressConnectionState::Disconnected | ExpressConnectionState::Interrupted => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "ExpressVPN failed to establish a tunnel for '{region_id}'"
                    ));
                }
            }
            ExpressConnectionState::Connecting
            | ExpressConnectionState::Reconnecting
            | ExpressConnectionState::Disconnecting
            | ExpressConnectionState::Other(_) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "Timed out waiting for ExpressVPN to connect to '{region_id}'"
                    ));
                }
            }
        }
        thread::sleep(Duration::from_millis(350));
    }
}

pub fn disconnect(bin: &Path) -> Result<(), String> {
    run_ctl(bin, &["disconnect"], 15)?;
    Ok(())
}

pub fn set_protocol(bin: &Path, protocol: &str) -> Result<(), String> {
    let proto = protocol.trim();
    if !is_valid_protocol(proto) {
        return Err(format!("Unsupported ExpressVPN protocol '{proto}'"));
    }
    run_ctl(bin, &["set", "protocol", proto], 8)?;
    Ok(())
}

pub fn sort_regions(regions: &mut [VpnRegion]) {
    regions.sort_by(|a, b| {
        let rank = |r: &VpnRegion| -> u8 {
            if r.id == "smart" {
                0
            } else if r.country == "United States" {
                1
            } else {
                2
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.country.cmp(&b.country))
            .then_with(|| a.state.cmp(&b.state))
            .then_with(|| a.city.cmp(&b.city))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Convert a 2-letter ISO country code ("US", "JP", etc.) to its flag emoji.
pub fn country_code_to_flag(code: &str) -> String {
    let bytes = code.as_bytes();
    if bytes.len() != 2 || !bytes.iter().all(|b| b.is_ascii_alphabetic()) {
        return "🌍".to_string();
    }
    let c1 = char::from_u32(0x1F1E6 + (bytes[0].to_ascii_uppercase() - b'A') as u32);
    let c2 = char::from_u32(0x1F1E6 + (bytes[1].to_ascii_uppercase() - b'A') as u32);
    match (c1, c2) {
        (Some(a), Some(b)) => format!("{a}{b}"),
        _ => "🌍".to_string(),
    }
}

/// Parse an ExpressVPN region slug (e.g. `usa-new-york`, `canada-toronto-2`, `japan-tokyo`)
/// into a structured Country / State / City `VpnRegion`.
pub fn parse_expressvpn_region(slug: &str) -> VpnRegion {
    let id = slug.trim().to_string();
    let lower = id.to_lowercase();

    if lower == "smart" {
        return VpnRegion {
            id,
            country: "Smart Location".to_string(),
            country_code: String::new(),
            state: None,
            city: "Auto (Fastest)".to_string(),
        };
    }

    if let Some(rest) = lower.strip_prefix("usa-") {
        let (state, city) = parse_us_location(rest);
        return VpnRegion {
            id,
            country: "United States".to_string(),
            country_code: "US".to_string(),
            state,
            city,
        };
    }

    if let Some(rest) = lower.strip_prefix("canada-") {
        let (state, city) = parse_canada_location(rest);
        return VpnRegion {
            id,
            country: "Canada".to_string(),
            country_code: "CA".to_string(),
            state,
            city,
        };
    }

    if let Some(rest) = lower.strip_prefix("australia-") {
        let (state, city) = parse_australia_location(rest);
        return VpnRegion {
            id,
            country: "Australia".to_string(),
            country_code: "AU".to_string(),
            state,
            city,
        };
    }

    if let Some(rest) = lower.strip_prefix("uk-") {
        let (state, city) = parse_uk_location(rest);
        return VpnRegion {
            id,
            country: "United Kingdom".to_string(),
            country_code: "GB".to_string(),
            state,
            city,
        };
    }

    const PREFIX_COUNTRIES: &[(&str, &str, &str)] = &[
        ("germany-", "Germany", "DE"),
        ("france-", "France", "FR"),
        ("spain-", "Spain", "ES"),
        ("italy-", "Italy", "IT"),
        ("netherlands-", "Netherlands", "NL"),
        ("japan-", "Japan", "JP"),
        ("singapore-", "Singapore", "SG"),
        ("india-", "India", "IN"),
        ("hong-kong", "Hong Kong", "HK"),
        ("switzerland", "Switzerland", "CH"),
        ("sweden", "Sweden", "SE"),
        ("brazil", "Brazil", "BR"),
        ("south-korea", "South Korea", "KR"),
        ("taiwan", "Taiwan", "TW"),
    ];

    for (prefix, country, code) in PREFIX_COUNTRIES {
        if prefix.ends_with('-') {
            if let Some(rest) = lower.strip_prefix(prefix) {
                let city = format_city_with_suffix(rest);
                return VpnRegion {
                    id,
                    country: (*country).to_string(),
                    country_code: (*code).to_string(),
                    state: None,
                    city,
                };
            }
        } else if lower == *prefix || lower.starts_with(&format!("{prefix}-")) {
            let suffix = lower.strip_prefix(prefix).unwrap_or("").trim_start_matches('-');
            let city = if suffix.is_empty() {
                (*country).to_string()
            } else if suffix.chars().all(|c| c.is_ascii_digit()) {
                format!("{country} #{suffix}")
            } else {
                format_city_with_suffix(suffix)
            };
            return VpnRegion {
                id,
                country: (*country).to_string(),
                country_code: (*code).to_string(),
                state: None,
                city,
            };
        }
    }

    if lower == "gaming-europe" {
        return VpnRegion {
            id,
            country: "Europe (Gaming)".to_string(),
            country_code: "EU".to_string(),
            state: None,
            city: "Gaming Europe".to_string(),
        };
    }

    let (country, code) = lookup_single_country(&lower);
    VpnRegion {
        id,
        country: country.clone(),
        country_code: code.to_string(),
        state: None,
        city: country,
    }
}

fn split_trailing_number(slug: &str) -> (&str, Option<&str>) {
    if let Some((base, tail)) = slug.rsplit_once('-') {
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            return (base, Some(tail));
        }
    }
    (slug, None)
}

fn format_city_with_suffix(slug: &str) -> String {
    let (base, num) = split_trailing_number(slug);
    let nice = title_case_slug(base);
    match num {
        Some(n) => format!("{nice} #{n}"),
        None => nice,
    }
}

fn title_case_slug(slug: &str) -> String {
    const LOWER_WORDS: &[&str] = &["and", "of", "the", "via"];
    slug.split('-')
        .enumerate()
        .map(|(idx, part)| {
            if part.is_empty() {
                return String::new();
            }
            if part == "cbd" || part == "dc" || part == "uk" || part == "usa" {
                return part.to_ascii_uppercase();
            }
            if let Some(inner) = part.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
                return format!("({})", title_case_word(inner, idx == 0));
            }
            if let Some(inner) = part.strip_prefix('(') {
                return format!("({}", title_case_word(inner, idx == 0));
            }
            if let Some(inner) = part.strip_suffix(')') {
                return format!("{})", title_case_word(inner, idx == 0));
            }
            if idx > 0 && LOWER_WORDS.contains(&part) {
                return part.to_string();
            }
            title_case_word(part, idx == 0)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn title_case_word(word: &str, _is_first: bool) -> String {
    if word == "uk" || word == "dc" || word == "cbd" {
        return word.to_ascii_uppercase();
    }
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn parse_us_location(rest: &str) -> (Option<String>, String) {
    let (base, num) = split_trailing_number(rest);
    let mapped: Option<(&str, &str)> = match base {
        "birmingham" => Some(("Alabama", "Birmingham")),
        "anchorage" => Some(("Alaska", "Anchorage")),
        "phoenix" => Some(("Arizona", "Phoenix")),
        "little-rock" => Some(("Arkansas", "Little Rock")),
        "los-angeles" => Some(("California", "Los Angeles")),
        "san-francisco" => Some(("California", "San Francisco")),
        "santa-monica" => Some(("California", "Santa Monica")),
        "denver" => Some(("Colorado", "Denver")),
        "bridgeport" => Some(("Connecticut", "Bridgeport")),
        "wilmington" => Some(("Delaware", "Wilmington")),
        "washington-dc" => Some(("District of Columbia", "Washington, DC")),
        "miami" => Some(("Florida", "Miami")),
        "tampa" => Some(("Florida", "Tampa")),
        "atlanta" => Some(("Georgia", "Atlanta")),
        "honolulu" => Some(("Hawaii", "Honolulu")),
        "boise" => Some(("Idaho", "Boise")),
        "chicago" => Some(("Illinois", "Chicago")),
        "indianapolis" => Some(("Indiana", "Indianapolis")),
        "des-moines" => Some(("Iowa", "Des Moines")),
        "wichita" => Some(("Kansas", "Wichita")),
        "louisville" => Some(("Kentucky", "Louisville")),
        "new-orleans" => Some(("Louisiana", "New Orleans")),
        "portland-maine" => Some(("Maine", "Portland")),
        "baltimore" => Some(("Maryland", "Baltimore")),
        "boston" => Some(("Massachusetts", "Boston")),
        "detroit" => Some(("Michigan", "Detroit")),
        "lincoln-park" => Some(("Michigan", "Lincoln Park")),
        "minneapolis" => Some(("Minnesota", "Minneapolis")),
        "jackson" => Some(("Mississippi", "Jackson")),
        "st.-louis" | "st-louis" => Some(("Missouri", "St. Louis")),
        "billings" => Some(("Montana", "Billings")),
        "omaha" => Some(("Nebraska", "Omaha")),
        "las-vegas" => Some(("Nevada", "Las Vegas")),
        "manchester" => Some(("New Hampshire", "Manchester")),
        "new-jersey" => Some(("New Jersey", "New Jersey")),
        "albuquerque" => Some(("New Mexico", "Albuquerque")),
        "new-york" => Some(("New York", "New York")),
        "brooklyn" => Some(("New York", "Brooklyn")),
        "charlotte" => Some(("North Carolina", "Charlotte")),
        "fargo" => Some(("North Dakota", "Fargo")),
        "columbus" => Some(("Ohio", "Columbus")),
        "oklahoma-city" => Some(("Oklahoma", "Oklahoma City")),
        "portland-oregon" => Some(("Oregon", "Portland")),
        "philadelphia" => Some(("Pennsylvania", "Philadelphia")),
        "providence" => Some(("Rhode Island", "Providence")),
        "charleston-south-carolina" => Some(("South Carolina", "Charleston")),
        "sioux-falls" => Some(("South Dakota", "Sioux Falls")),
        "nashville" => Some(("Tennessee", "Nashville")),
        "dallas" => Some(("Texas", "Dallas")),
        "houston" => Some(("Texas", "Houston")),
        "salt-lake-city" => Some(("Utah", "Salt Lake City")),
        "burlington" => Some(("Vermont", "Burlington")),
        "virginia-beach" => Some(("Virginia", "Virginia Beach")),
        "seattle" => Some(("Washington", "Seattle")),
        "charleston-west-virginia" => Some(("West Virginia", "Charleston")),
        "milwaukee" => Some(("Wisconsin", "Milwaukee")),
        "cheyenne" => Some(("Wyoming", "Cheyenne")),
        _ => None,
    };

    match mapped {
        Some((state, city_base)) => {
            let city = match num {
                Some(n) => format!("{city_base} #{n}"),
                None => city_base.to_string(),
            };
            (Some(state.to_string()), city)
        }
        None => (None, format_city_with_suffix(rest)),
    }
}

fn parse_canada_location(rest: &str) -> (Option<String>, String) {
    let (base, num) = split_trailing_number(rest);
    let mapped = match base {
        "montreal" => Some(("Quebec", "Montreal")),
        "toronto" => Some(("Ontario", "Toronto")),
        "calgary" => Some(("Alberta", "Calgary")),
        "vancouver" => Some(("British Columbia", "Vancouver")),
        _ => None,
    };
    match mapped {
        Some((prov, city_base)) => {
            let city = match num {
                Some(n) => format!("{city_base} #{n}"),
                None => city_base.to_string(),
            };
            (Some(prov.to_string()), city)
        }
        None => (None, format_city_with_suffix(rest)),
    }
}

fn parse_australia_location(rest: &str) -> (Option<String>, String) {
    let (base, num) = split_trailing_number(rest);
    let mapped = match base {
        "sydney" => Some(("New South Wales", "Sydney")),
        "woolloomooloo" => Some(("New South Wales", "Woolloomooloo")),
        "melbourne" => Some(("Victoria", "Melbourne")),
        "brisbane" => Some(("Queensland", "Brisbane")),
        "adelaide" => Some(("South Australia", "Adelaide")),
        "perth" => Some(("Western Australia", "Perth")),
        _ => None,
    };
    match mapped {
        Some((state, city_base)) => {
            let city = match num {
                Some(n) => format!("{city_base} #{n}"),
                None => city_base.to_string(),
            };
            (Some(state.to_string()), city)
        }
        None => (None, format_city_with_suffix(rest)),
    }
}

fn parse_uk_location(rest: &str) -> (Option<String>, String) {
    let (base, num) = split_trailing_number(rest);
    let mapped = match base {
        "london" => Some(("London", "London")),
        "east-london" => Some(("London", "East London")),
        "docklands" => Some(("London", "Docklands")),
        "tottenham" => Some(("London", "Tottenham")),
        "wembley" => Some(("London", "Wembley")),
        "manchester" => Some(("North West", "Manchester")),
        "midlands" => Some(("Midlands", "Midlands")),
        _ => None,
    };
    match mapped {
        Some((region, city_base)) => {
            let city = match num {
                Some(n) => format!("{city_base} #{n}"),
                None => city_base.to_string(),
            };
            (Some(region.to_string()), city)
        }
        None => (None, format_city_with_suffix(rest)),
    }
}

fn lookup_single_country(slug: &str) -> (String, &'static str) {
    let code = match slug {
        "albania" => "AL",
        "algeria" => "DZ",
        "andorra" => "AD",
        "angola" => "AO",
        "argentina" => "AR",
        "armenia" => "AM",
        "austria" => "AT",
        "azerbaijan" => "AZ",
        "bahamas" => "BS",
        "bangladesh" => "BD",
        "barbados" => "BB",
        "belarus" => "BY",
        "belgium" => "BE",
        "belize" => "BZ",
        "bermuda" => "BM",
        "bhutan" => "BT",
        "bolivia" => "BO",
        "bosnia-and-herzegovina" => "BA",
        "brunei" => "BN",
        "bulgaria" => "BG",
        "cambodia" => "KH",
        "cayman-islands" => "KY",
        "chile" => "CL",
        "china" => "CN",
        "colombia" => "CO",
        "costa-rica" => "CR",
        "croatia" => "HR",
        "cuba" => "CU",
        "cyprus" => "CY",
        "czech-republic" => "CZ",
        "denmark" => "DK",
        "dominican-republic" => "DO",
        "ecuador" => "EC",
        "egypt" => "EG",
        "estonia" => "EE",
        "fiji" => "FJ",
        "finland" => "FI",
        "georgia" => "GE",
        "ghana" => "GH",
        "greece" => "GR",
        "greenland" => "GL",
        "guam" => "GU",
        "guatemala" => "GT",
        "honduras" => "HN",
        "hungary" => "HU",
        "iceland" => "IS",
        "indonesia" => "ID",
        "ireland" => "IE",
        "isle-of-man" => "IM",
        "israel" => "IL",
        "jamaica" => "JM",
        "jersey" => "JE",
        "jordan" => "JO",
        "kazakhstan" => "KZ",
        "kenya" => "KE",
        "kuwait" => "KW",
        "kyrgyzstan" => "KG",
        "laos" => "LA",
        "latvia" => "LV",
        "lebanon" => "LB",
        "libya" => "LY",
        "liechtenstein" => "LI",
        "lithuania" => "LT",
        "luxembourg" => "LU",
        "macau" => "MO",
        "malaysia" => "MY",
        "maldives" => "MV",
        "malta" => "MT",
        "mexico" => "MX",
        "moldova" => "MD",
        "monaco" => "MC",
        "mongolia" => "MN",
        "montenegro" => "ME",
        "morocco" => "MA",
        "myanmar" => "MM",
        "nepal" => "NP",
        "new-zealand" => "NZ",
        "nigeria" => "NG",
        "north-macedonia" => "MK",
        "norway" => "NO",
        "oman" => "OM",
        "pakistan" => "PK",
        "panama" => "PA",
        "papua-new-guinea" => "PG",
        "peru" => "PE",
        "philippines" => "PH",
        "poland" => "PL",
        "portugal" => "PT",
        "puerto-rico" => "PR",
        "qatar" => "QA",
        "romania" => "RO",
        "saint-lucia" => "LC",
        "saudi-arabia" => "SA",
        "serbia" => "RS",
        "slovakia" => "SK",
        "slovenia" => "SI",
        "south-africa" => "ZA",
        "sri-lanka" => "LK",
        "tajikistan" => "TJ",
        "thailand" => "TH",
        "trinidad-and-tobago" => "TT",
        "turkey" => "TR",
        "ukraine" => "UA",
        "united-arab-emirates" => "AE",
        "uruguay" => "UY",
        "uzbekistan" => "UZ",
        "venezuela" => "VE",
        "vietnam" => "VN",
        _ => "",
    };
    (title_case_slug(slug), code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_us_states_and_cities_accurately() {
        let ny = parse_expressvpn_region("usa-new-york");
        assert_eq!(ny.country, "United States");
        assert_eq!(ny.country_code, "US");
        assert_eq!(ny.state.as_deref(), Some("New York"));
        assert_eq!(ny.city, "New York");

        let la = parse_expressvpn_region("usa-los-angeles-3");
        assert_eq!(la.state.as_deref(), Some("California"));
        assert_eq!(la.city, "Los Angeles #3");
        assert_eq!(la.display_location(), "Los Angeles #3, California, United States");

        let lp = parse_expressvpn_region("usa-lincoln-park");
        assert_eq!(lp.state.as_deref(), Some("Michigan"));
        assert_eq!(lp.city, "Lincoln Park");

        let ch_sc = parse_expressvpn_region("usa-charleston-south-carolina");
        assert_eq!(ch_sc.state.as_deref(), Some("South Carolina"));
        assert_eq!(ch_sc.city, "Charleston");

        let ch_wv = parse_expressvpn_region("usa-charleston-west-virginia");
        assert_eq!(ch_wv.state.as_deref(), Some("West Virginia"));
        assert_eq!(ch_wv.city, "Charleston");

        let stl = parse_expressvpn_region("usa-st.-louis");
        assert_eq!(stl.state.as_deref(), Some("Missouri"));
        assert_eq!(stl.city, "St. Louis");
    }

    #[test]
    fn parses_international_regions_and_flags() {
        let tokyo = parse_expressvpn_region("japan-tokyo");
        assert_eq!(tokyo.country, "Japan");
        assert_eq!(tokyo.country_code, "JP");
        assert_eq!(tokyo.city, "Tokyo");
        assert_eq!(tokyo.flag(), "🇯🇵");

        let tor = parse_expressvpn_region("canada-toronto-2");
        assert_eq!(tor.country, "Canada");
        assert_eq!(tor.state.as_deref(), Some("Ontario"));
        assert_eq!(tor.city, "Toronto #2");

        let syd = parse_expressvpn_region("australia-sydney-2");
        assert_eq!(syd.country, "Australia");
        assert_eq!(syd.state.as_deref(), Some("New South Wales"));
        assert_eq!(syd.city, "Sydney #2");

        let hk = parse_expressvpn_region("hong-kong-1");
        assert_eq!(hk.country, "Hong Kong");
        assert_eq!(hk.city, "Hong Kong #1");

        let sg = parse_expressvpn_region("singapore-cbd");
        assert_eq!(sg.country, "Singapore");
        assert_eq!(sg.city, "CBD");

        let uae = parse_expressvpn_region("united-arab-emirates");
        assert_eq!(uae.country, "United Arab Emirates");
        assert_eq!(uae.country_code, "AE");
        assert_eq!(uae.city, "United Arab Emirates");
    }

    #[test]
    fn sorts_smart_then_us_then_alphabetical() {
        let mut regions = vec![
            parse_expressvpn_region("japan-tokyo"),
            parse_expressvpn_region("usa-atlanta"),
            parse_expressvpn_region("smart"),
            parse_expressvpn_region("canada-vancouver"),
            parse_expressvpn_region("usa-los-angeles-1"),
        ];
        sort_regions(&mut regions);
        let ids: Vec<&str> = regions.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "smart",
                "usa-los-angeles-1",
                "usa-atlanta",
                "canada-vancouver",
                "japan-tokyo"
            ]
        );
    }

    #[test]
    fn rejects_cli_flag_injection_in_region_and_protocol() {
        assert!(is_valid_region_id("usa-new-york"));
        assert!(is_valid_region_id("usa-st.-louis"));
        assert!(is_valid_region_id("smart"));
        assert!(!is_valid_region_id("--help"));
        assert!(!is_valid_region_id("-v"));
        assert!(!is_valid_region_id("usa;rm -rf /"));
        assert!(!is_valid_region_id("usa\nnew-york"));
        assert!(!is_valid_region_id(""));

        assert!(is_valid_protocol("wireguard"));
        assert!(is_valid_protocol("lightwayudp"));
        assert!(!is_valid_protocol("--exec"));
        assert!(!is_valid_protocol("invalidproto"));
    }
}
