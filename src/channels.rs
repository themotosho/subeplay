use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::security;
use crate::youtube;

const MAX_FEED_BYTES: u64 = 24 * 1024 * 1024;
const FAMELACK_RAW_BASE: &str =
    "https://raw.githubusercontent.com/famelack/famelack-data/main/tv";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FamelackTarget {
    pub feed_url: String,
    pub default_title: String,
    pub initial_channel_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedChannel {
    pub number: Option<String>,
    pub name: String,
    pub url: String,
    pub group: String,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub country_code: Option<String>,
    #[serde(default)]
    pub country: String,
    pub tvg_id: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub referrer: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
}

impl FeedChannel {
    pub fn flag(&self) -> String {
        match self.country_code.as_deref() {
            Some(code) if code.len() == 2 && code.is_ascii() => {
                crate::vpn::expressvpn::country_code_to_flag(code)
            }
            _ => "🌍".to_string(),
        }
    }

    pub fn effective_categories(&self) -> Vec<&str> {
        if !self.categories.is_empty() {
            self.categories.iter().map(String::as_str).collect()
        } else if !self.group.is_empty() {
            self.group
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            vec!["General"]
        }
    }

    pub fn effective_country(&self) -> &str {
        if self.country.is_empty() {
            "International"
        } else {
            &self.country
        }
    }
}

/// Maps a `famelack.com/tv/...` web URL (e.g. `https://famelack.com/tv/jp/5AwBtXUe7BPXia`)
/// into its backing open-source JSON channel feed and optional initial channel nanoid.
pub fn rewrite_famelack_page_url(uri: &str) -> Option<FamelackTarget> {
    let trimmed = uri.trim();
    if !security::is_safe_http_url(trimmed) {
        return None;
    }
    let after_scheme = trimmed.split_once("://")?.1;
    let (authority, rest) = match after_scheme.find(['/', '?', '#']) {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, ""),
    };
    if authority.contains('@') {
        return None;
    }
    let host = authority
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(host.as_str(), "famelack.com" | "www.famelack.com") {
        return None;
    }

    let path = rest.split(['?', '#']).next().unwrap_or("");
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    if segs.is_empty() || (segs.len() == 1 && segs[0].eq_ignore_ascii_case("tv")) {
        return Some(FamelackTarget {
            feed_url: format!("{FAMELACK_RAW_BASE}/categories/all.json"),
            default_title: "Famelack Global Live TV".to_string(),
            initial_channel_id: None,
        });
    }

    if !segs[0].eq_ignore_ascii_case("tv") {
        return None;
    }

    // `/tv/categories/<slug>`
    if segs.len() >= 3 && segs[1].eq_ignore_ascii_case("categories") {
        let slug = segs[2].to_ascii_lowercase();
        if !slug.is_empty()
            && slug.len() <= 32
            && slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            let title = if slug == "all" {
                "Famelack Global Live TV".to_string()
            } else {
                format!("Famelack {} TV", capitalize_ascii(&slug))
            };
            return Some(FamelackTarget {
                feed_url: format!("{FAMELACK_RAW_BASE}/categories/{slug}.json"),
                default_title: title,
                initial_channel_id: None,
            });
        }
        return None;
    }

    // `/tv/<cc>` or `/tv/<cc>/<nanoid>`
    let cc_raw = segs[1];
    if let Some((iso, country_name)) = normalize_country_code(cc_raw) {
        let cc_lower = iso.to_ascii_lowercase();
        let initial_channel_id = segs.get(2).and_then(|id| {
            let valid = (4..=32).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
            valid.then(|| (*id).to_string())
        });
        return Some(FamelackTarget {
            feed_url: format!("{FAMELACK_RAW_BASE}/countries/{cc_lower}.json"),
            default_title: format!("Famelack {country_name} Live TV"),
            initial_channel_id,
        });
    }

    None
}

fn capitalize_ascii(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Heuristic: returns true if a URI or local path might be a multi-channel playlist feed
/// (M3U / M3U8 / PLS / Famelack JSON) worth probing before passing straight to libmpv.
pub fn looks_like_playlist_feed(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    let without_query = lower.split('?').next().unwrap_or(&lower);
    if without_query.ends_with(".m3u")
        || without_query.ends_with(".m3u8")
        || without_query.ends_with(".pls")
        || without_query.ends_with(".json")
    {
        return true;
    }
    if rewrite_famelack_page_url(uri).is_some() {
        return true;
    }
    lower.contains("type=m3u")
        || lower.contains("output=m3u")
        || lower.contains("format=m3u")
        || lower.contains("/playlist.m3u")
}

/// Fetch or read a feed URI and parse channels if it is a multi-channel M3U / PLS / Famelack JSON playlist.
/// Returns `Ok(Some(channels))` for multi-channel feeds, `Ok(None)` for regular HLS / media streams.
pub fn probe_feed_channels(
    uri: &str,
    user_agent: Option<&str>,
    proxy_url: Option<&str>,
) -> Result<Option<Vec<FeedChannel>>, String> {
    let rewritten = rewrite_famelack_page_url(uri);
    let effective_uri = rewritten
        .as_ref()
        .map(|t| t.feed_url.as_str())
        .unwrap_or(uri);
    let trimmed = effective_uri.trim();
    let lower = trimmed.to_ascii_lowercase();

    let text = if lower.starts_with("http://") || lower.starts_with("https://") {
        let mut builder = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(8))
            .timeout_read(Duration::from_secs(20));
        if let Some(p) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
            let proxy = ureq::Proxy::new(p).map_err(|e| format!("Invalid VPN proxy: {e}"))?;
            builder = builder.proxy(proxy);
        }
        let agent = builder.build();
        let mut req = agent.get(trimmed);
        if let Some(ua) = user_agent.and_then(security::sanitize_http_header_value) {
            req = req.set("User-Agent", &ua);
        }
        let resp = req.call().map_err(|e| format!("Feed fetch failed: {e}"))?;

        // Avoid downloading a massive binary video stream if the URL happens to serve raw video.
        if let Some(ct) = resp.header("Content-Type") {
            let ct_low = ct.to_ascii_lowercase();
            let looks_text = ct_low.contains("mpegurl")
                || ct_low.contains("m3u")
                || ct_low.contains("scpls")
                || ct_low.contains("json")
                || ct_low.contains("text/")
                || ct_low.contains("octet-stream")
                || ct_low.contains("application/vnd.apple");
            if !looks_text {
                return Ok(None);
            }
        }

        // Cap read to 24 MiB so large global IPTV lists (e.g. iptv-org index.m3u) load cleanly.
        let mut reader = resp.into_reader();
        let mut buf = Vec::new();
        reader
            .by_ref()
            .take(MAX_FEED_BYTES)
            .read_to_end(&mut buf)
            .map_err(|e| format!("Failed reading feed: {e}"))?;
        String::from_utf8_lossy(&buf).into_owned()
    } else {
        let path = Path::new(trimmed);
        if !path.is_file() {
            return Ok(None);
        }
        let mut file =
            File::open(path).map_err(|e| format!("Failed reading playlist file: {e}"))?;
        let mut bytes = Vec::new();
        file.by_ref()
            .take(MAX_FEED_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("Failed reading playlist file: {e}"))?;
        String::from_utf8_lossy(&bytes).into_owned()
    };

    let base = if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(trimmed)
    } else {
        None
    };

    if let Some(channels) = parse_famelack_json_channels(&text, base) {
        if !channels.is_empty() {
            return Ok(Some(channels));
        }
    }

    if let Some(channels) = parse_m3u_channels(&text, base) {
        if !channels.is_empty() {
            return Ok(Some(channels));
        }
    }

    if let Some(channels) = parse_pls_channels(&text, base) {
        if !channels.is_empty() {
            return Ok(Some(channels));
        }
    }

    Ok(None)
}

#[derive(Debug, Deserialize)]
struct FamelackChannelEntry {
    #[serde(default)]
    nanoid: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    sources: FamelackSources,
    #[serde(default)]
    country: Option<String>,
    #[serde(default, rename = "isGeoBlocked")]
    is_geo_blocked: bool,
}

#[derive(Debug, Default, Deserialize)]
struct FamelackSources {
    #[serde(default)]
    streams: Option<Vec<String>>,
    #[serde(default)]
    youtube: Option<Vec<String>>,
}

/// Parses Famelack JSON channel lists (`famelack/famelack-data`, e.g. `tv/countries/jp.json`
/// and `tv/categories/all.json`). Prefers direct HLS stream URLs when available and falls back
/// to validated YouTube Live watch URLs resolved natively at playback time.
pub fn parse_famelack_json_channels(
    content: &str,
    base_url: Option<&str>,
) -> Option<Vec<FeedChannel>> {
    let trimmed_start = content.trim_start_matches('\u{feff}').trim_start();
    if !trimmed_start.starts_with('[') {
        return None;
    }

    let entries: Vec<FamelackChannelEntry> = serde_json::from_str(trimmed_start).ok()?;
    let feed_category = base_url.and_then(infer_famelack_category_from_url);

    let mut channels = Vec::with_capacity(entries.len());
    for entry in entries {
        let direct_stream = entry
            .sources
            .streams
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|s| s.trim())
            .find(|u| security::is_safe_network_stream_url(u))
            .map(str::to_string);

        let youtube_stream = entry
            .sources
            .youtube
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .find_map(|u| youtube::extract_youtube_video_id(u))
            .map(|id| youtube::canonical_watch_url(&id));

        let (url, source_tag) = match (direct_stream, youtube_stream) {
            (Some(s), _) => (s, "Direct HLS"),
            (None, Some(yt)) => (yt, "YouTube Live"),
            (None, None) => continue,
        };

        let name = entry.name.trim();
        let name = if name.is_empty() {
            format!("Channel {}", channels.len() + 1)
        } else {
            name.to_string()
        };

        let (country_code, country) =
            infer_channel_country(entry.country.as_deref(), None, base_url);

        let mut categories = Vec::new();
        if let Some(ref cat) = feed_category {
            categories.push(cat.clone());
        }
        categories.push(source_tag.to_string());
        if entry.is_geo_blocked {
            categories.push("Geo-Blocked".to_string());
        }
        let group = categories.join("; ");

        let tvg_id = entry
            .nanoid
            .as_deref()
            .map(str::trim)
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 64
                    && !security::contains_control_chars(id)
            })
            .map(str::to_string);

        channels.push(FeedChannel {
            number: Some((channels.len() + 1).to_string()),
            name,
            url,
            group,
            categories,
            country_code,
            country,
            tvg_id,
            user_agent: None,
            referrer: None,
            origin: None,
        });
    }

    if channels.is_empty() {
        None
    } else {
        Some(channels)
    }
}

fn infer_famelack_category_from_url(url: &str) -> Option<String> {
    let clean = url.split('?').next().unwrap_or(url);
    let idx = clean.to_ascii_lowercase().find("/categories/")?;
    let after = &clean[idx + "/categories/".len()..];
    let stem = after.split('.').next()?.trim();
    if stem.is_empty() || stem.eq_ignore_ascii_case("all") {
        return None;
    }
    Some(capitalize_ascii(&stem.to_ascii_lowercase()))
}

/// Parses an IPTV / multi-channel `#EXTM3U` playlist.
/// Returns `None` for HLS media or master manifests (`#EXT-X-TARGETDURATION`, `#EXT-X-STREAM-INF`, etc.)
/// so HLS streams are handled natively by libmpv (which exposes all HLS variants via `edition-list`).
pub fn parse_m3u_channels(content: &str, base_url: Option<&str>) -> Option<Vec<FeedChannel>> {
    let trimmed_start = content.trim_start_matches('\u{feff}').trim_start();
    if !trimmed_start.starts_with("#EXTM3U") && !trimmed_start.contains("#EXTINF:") {
        return None;
    }

    // Distinguish HLS media/master manifests from IPTV multi-channel M3U lists.
    for line in trimmed_start.lines().take(60) {
        let l = line.trim();
        if l.starts_with("#EXT-X-TARGETDURATION")
            || l.starts_with("#EXT-X-MEDIA-SEQUENCE")
            || l.starts_with("#EXT-X-STREAM-INF")
            || l.starts_with("#EXT-X-PLAYLIST-TYPE")
            || l.starts_with("#EXT-X-ENDLIST")
        {
            return None;
        }
    }

    struct PendingChannelMeta {
        number: Option<String>,
        name: String,
        group: String,
        categories: Vec<String>,
        country_code: Option<String>,
        country: String,
        tvg_id: Option<String>,
        user_agent: Option<String>,
        referrer: Option<String>,
        origin: Option<String>,
    }

    let mut channels = Vec::new();
    let mut pending_meta: Option<PendingChannelMeta> = None;

    for raw_line in trimmed_start.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let (attrs_part, display_name) = split_extinf(rest);
            let group = extract_m3u_attr(attrs_part, "group-title")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "General".to_string());
            let categories = split_categories(&group);
            let number = extract_m3u_attr(attrs_part, "tvg-chno")
                .or_else(|| extract_m3u_attr(attrs_part, "channel-number"))
                .filter(|s| !s.is_empty());
            let tvg_id = extract_m3u_attr(attrs_part, "tvg-id").filter(|s| !s.is_empty());
            let explicit_country = extract_m3u_attr(attrs_part, "tvg-country")
                .filter(|s| !s.is_empty());
            let (country_code, country) =
                infer_channel_country(explicit_country.as_deref(), tvg_id.as_deref(), base_url);
            let user_agent = extract_m3u_attr(attrs_part, "http-user-agent")
                .or_else(|| extract_m3u_attr(attrs_part, "user-agent"))
                .and_then(|s| security::sanitize_http_header_value(&s));
            let referrer = extract_m3u_attr(attrs_part, "http-referrer")
                .or_else(|| extract_m3u_attr(attrs_part, "http-referer"))
                .or_else(|| extract_m3u_attr(attrs_part, "referrer"))
                .or_else(|| extract_m3u_attr(attrs_part, "referer"))
                .and_then(|s| security::sanitize_http_url_header(&s));
            let origin = extract_m3u_attr(attrs_part, "http-origin")
                .or_else(|| extract_m3u_attr(attrs_part, "origin"))
                .and_then(|s| security::sanitize_http_url_header(&s));
            let fallback_name = extract_m3u_attr(attrs_part, "tvg-name").unwrap_or_default();
            let name = if !display_name.is_empty() {
                display_name
            } else if !fallback_name.is_empty() {
                fallback_name
            } else {
                format!("Channel {}", channels.len() + 1)
            };
            pending_meta = Some(PendingChannelMeta {
                number,
                name,
                group,
                categories,
                country_code,
                country,
                tvg_id,
                user_agent,
                referrer,
                origin,
            });
            continue;
        }

        if let Some(group_val) = line.strip_prefix("#EXTGRP:") {
            if let Some(ref mut meta) = pending_meta {
                let g = group_val.trim();
                if !g.is_empty() {
                    meta.group = g.to_string();
                    meta.categories = split_categories(g);
                }
            }
            continue;
        }

        if let Some(opt) = line.strip_prefix("#EXTVLCOPT:") {
            if let Some((k, v)) = opt.trim().split_once('=') {
                let val = v.trim().trim_matches('"').to_string();
                if !val.is_empty() {
                    let (country_code, country) = infer_channel_country(None, None, base_url);
                    let meta = pending_meta.get_or_insert_with(|| PendingChannelMeta {
                        number: None,
                        name: format!("Channel {}", channels.len() + 1),
                        group: "General".to_string(),
                        categories: vec!["General".to_string()],
                        country_code,
                        country,
                        tvg_id: None,
                        user_agent: None,
                        referrer: None,
                        origin: None,
                    });
                    match k.trim().to_ascii_lowercase().as_str() {
                        "http-user-agent" | "user-agent" => {
                            if let Some(clean) = security::sanitize_http_header_value(&val) {
                                meta.user_agent = Some(clean);
                            }
                        }
                        "http-referrer" | "http-referer" | "referrer" | "referer" => {
                            if let Some(clean) = security::sanitize_http_url_header(&val) {
                                meta.referrer = Some(clean);
                            }
                        }
                        "http-origin" | "origin" => {
                            if let Some(clean) = security::sanitize_http_url_header(&val) {
                                meta.origin = Some(clean);
                            }
                        }
                        _ => {}
                    }
                }
            }
            continue;
        }

        if line.starts_with('#') {
            continue;
        }

        let (raw_url, pipe_ua, pipe_ref, pipe_origin) = split_pipe_headers(line);
        let resolved_url = resolve_url(raw_url, base_url);
        let is_remote = base_url.is_some();
        if !is_allowed_channel_url(&resolved_url, is_remote) {
            pending_meta = None;
            continue;
        }
        if let Some(meta) = pending_meta.take() {
            channels.push(FeedChannel {
                number: meta.number,
                name: meta.name,
                url: resolved_url,
                group: meta.group,
                categories: meta.categories,
                country_code: meta.country_code,
                country: meta.country,
                tvg_id: meta.tvg_id,
                user_agent: pipe_ua.or(meta.user_agent),
                referrer: pipe_ref.or(meta.referrer),
                origin: pipe_origin.or(meta.origin),
            });
        } else if resolved_url.contains("://") {
            let (country_code, country) = infer_channel_country(None, None, base_url);
            channels.push(FeedChannel {
                number: None,
                name: format!("Channel {}", channels.len() + 1),
                url: resolved_url,
                group: "General".to_string(),
                categories: vec!["General".to_string()],
                country_code,
                country,
                tvg_id: None,
                user_agent: pipe_ua,
                referrer: pipe_ref,
                origin: pipe_origin,
            });
        }
    }

    if channels.len() >= 2 {
        Some(channels)
    } else {
        None
    }
}

/// Parses a Shoutcast/Icecast/IPTV `.pls` multi-channel playlist.
pub fn parse_pls_channels(content: &str, base_url: Option<&str>) -> Option<Vec<FeedChannel>> {
    let trimmed = content.trim_start_matches('\u{feff}').trim_start();
    if !trimmed.to_ascii_lowercase().starts_with("[playlist]") {
        return None;
    }

    let mut urls: std::collections::BTreeMap<usize, String> = std::collections::BTreeMap::new();
    let mut titles: std::collections::BTreeMap<usize, String> = std::collections::BTreeMap::new();

    for raw_line in trimmed.lines() {
        let line = raw_line.trim();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k_low = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if let Some(num_str) = k_low.strip_prefix("file") {
            if let Ok(n) = num_str.parse::<usize>() {
                urls.insert(n, resolve_url(val, base_url));
            }
        } else if let Some(num_str) = k_low.strip_prefix("title") {
            if let Ok(n) = num_str.parse::<usize>() {
                titles.insert(n, val.to_string());
            }
        }
    }

    let is_remote = base_url.is_some();
    let channels: Vec<FeedChannel> = urls
        .into_iter()
        .filter_map(|(n, url)| {
            let (clean_url, ua, referrer, origin) = split_pipe_headers(&url);
            if !is_allowed_channel_url(clean_url, is_remote) {
                return None;
            }
            Some(FeedChannel {
                number: Some(n.to_string()),
                name: titles
                    .remove(&n)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Channel {n}")),
                url: clean_url.to_string(),
                group: "Playlist".to_string(),
                categories: vec!["Playlist".to_string()],
                country_code: None,
                country: "International".to_string(),
                tvg_id: None,
                user_agent: ua,
                referrer,
                origin,
            })
        })
        .collect();

    if channels.len() >= 2 {
        Some(channels)
    } else {
        None
    }
}

fn split_extinf(rest: &str) -> (&str, String) {
    // Find the first comma outside double-quoted attribute values.
    let mut in_quotes = false;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                let attrs = &rest[..idx];
                let name = rest[idx + 1..].trim().to_string();
                return (attrs, name);
            }
            _ => {}
        }
    }
    (rest, String::new())
}

fn is_allowed_channel_url(url: &str, is_remote_playlist: bool) -> bool {
    if security::is_dangerous_mpv_uri(url) {
        return false;
    }
    if is_remote_playlist {
        security::is_safe_network_stream_url(url)
    } else {
        !url.trim().is_empty()
    }
}

fn extract_m3u_attr(attrs: &str, key: &str) -> Option<String> {
    let key_lower = key.to_ascii_lowercase();
    let bytes = attrs.as_bytes();
    let mut i = 0;
    let mut in_quotes = false;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            in_quotes = !in_quotes;
            i += 1;
            continue;
        }
        if !in_quotes {
            let at_boundary = i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b',';
            if at_boundary && attrs[i..].len() > key_lower.len() {
                let candidate_end = i + key_lower.len();
                if attrs.is_char_boundary(candidate_end)
                    && attrs[i..candidate_end].eq_ignore_ascii_case(&key_lower)
                    && bytes.get(candidate_end) == Some(&b'=')
                {
                    let tail = &attrs[candidate_end + 1..];
                    if let Some(after_quote) = tail.strip_prefix('"') {
                        let end = after_quote.find('"')?;
                        return Some(after_quote[..end].trim().to_string());
                    } else {
                        let end = tail
                            .find(|c: char| c.is_whitespace() || c == ',')
                            .unwrap_or(tail.len());
                        return Some(tail[..end].trim().to_string());
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Parse Kodi/VLC pipe-appended stream headers (`https://.../live.m3u8|User-Agent=...&Referer=...`).
fn split_pipe_headers(line: &str) -> (&str, Option<String>, Option<String>, Option<String>) {
    let Some((url_part, header_part)) = line.split_once('|') else {
        return (line.trim(), None, None, None);
    };
    let mut ua = None;
    let mut referrer = None;
    let mut origin = None;
    for pair in header_part.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let val = percent_decode(v.trim());
        if val.is_empty() {
            continue;
        }
        match k.trim().to_ascii_lowercase().as_str() {
            "user-agent" | "http-user-agent" => {
                ua = security::sanitize_http_header_value(&val);
            }
            "referer" | "referrer" | "http-referer" | "http-referrer" => {
                referrer = security::sanitize_http_url_header(&val);
            }
            "origin" | "http-origin" => {
                origin = security::sanitize_http_url_header(&val);
            }
            _ => {}
        }
    }
    (url_part.trim(), ua, referrer, origin)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn resolve_url(raw: &str, base_url: Option<&str>) -> String {
    if raw.contains("://") {
        return raw.to_string();
    }
    let Some(base) = base_url else {
        return raw.to_string();
    };
    if raw.starts_with("//") {
        if let Some(scheme_end) = base.find("://") {
            return format!("{}:{raw}", &base[..scheme_end]);
        }
    }
    if raw.starts_with('/') {
        if let Some(scheme_end) = base.find("://") {
            let after_scheme = &base[scheme_end + 3..];
            let host_end = after_scheme.find('/').unwrap_or(after_scheme.len());
            return format!("{}{raw}", &base[..scheme_end + 3 + host_end]);
        }
    }
    let clean_base = base.split('?').next().unwrap_or(base);
    if let Some(slash) = clean_base.rfind('/') {
        format!("{}/{raw}", &clean_base[..slash])
    } else {
        raw.to_string()
    }
}

fn split_categories(group_title: &str) -> Vec<String> {
    let mut cats = Vec::new();
    for raw in group_title.split(';') {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !cats.iter().any(|c: &String| c.eq_ignore_ascii_case(trimmed)) {
            cats.push(trimmed.to_string());
        }
    }
    if cats.is_empty() {
        cats.push("General".to_string());
    }
    cats
}

/// Infer `(ISO_CODE, Country Name)` from `tvg-country`, `tvg-id` (e.g. `ESPN.us@HD`, `BBCNews.uk@SD`),
/// or country-specific feed URLs (e.g. `.../countries/jp.m3u`).
fn infer_channel_country(
    explicit_country: Option<&str>,
    tvg_id: Option<&str>,
    base_url: Option<&str>,
) -> (Option<String>, String) {
    if let Some(raw) = explicit_country {
        let trimmed = raw.trim();
        let first = trimmed.split(';').next().unwrap_or(trimmed).trim();
        if let Some((code, name)) = normalize_country_code(first) {
            return (Some(code.to_string()), name.to_string());
        }
        if !first.is_empty() {
            return (None, first.to_string());
        }
    }

    if let Some(tid) = tvg_id {
        let before_at = tid.split('@').next().unwrap_or(tid);
        if let Some((_, suffix)) = before_at.rsplit_once('.') {
            if let Some((code, name)) = normalize_country_code(suffix) {
                return (Some(code.to_string()), name.to_string());
            }
        }
    }

    // Fallback: country-specific playlist URL like `.../countries/jp.m3u`
    if let Some(url) = base_url {
        let clean = url.split('?').next().unwrap_or(url);
        if let Some(idx) = clean.to_ascii_lowercase().find("/countries/") {
            let after = &clean[idx + "/countries/".len()..];
            let stem = after.split('.').next().unwrap_or("");
            if let Some((code, name)) = normalize_country_code(stem) {
                return (Some(code.to_string()), name.to_string());
            }
        }
    }

    (None, "International".to_string())
}

fn normalize_country_code(raw: &str) -> Option<(&'static str, &'static str)> {
    if raw.len() != 2 || !raw.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let upper = raw.to_ascii_uppercase();
    // Normalize IPTV-org `.uk` -> ISO `GB` so flag emoji renders 🇬🇧.
    let iso = match upper.as_str() {
        "UK" => "GB",
        other => other,
    };
    iso_country_name(iso)
}

fn iso_country_name(code: &str) -> Option<(&'static str, &'static str)> {
    match code {
        "AD" => Some(("AD", "Andorra")),
        "AE" => Some(("AE", "United Arab Emirates")),
        "AF" => Some(("AF", "Afghanistan")),
        "AG" => Some(("AG", "Antigua and Barbuda")),
        "AI" => Some(("AI", "Anguilla")),
        "AL" => Some(("AL", "Albania")),
        "AM" => Some(("AM", "Armenia")),
        "AO" => Some(("AO", "Angola")),
        "AR" => Some(("AR", "Argentina")),
        "AS" => Some(("AS", "American Samoa")),
        "AT" => Some(("AT", "Austria")),
        "AU" => Some(("AU", "Australia")),
        "AW" => Some(("AW", "Aruba")),
        "AZ" => Some(("AZ", "Azerbaijan")),
        "BA" => Some(("BA", "Bosnia and Herzegovina")),
        "BB" => Some(("BB", "Barbados")),
        "BD" => Some(("BD", "Bangladesh")),
        "BE" => Some(("BE", "Belgium")),
        "BF" => Some(("BF", "Burkina Faso")),
        "BG" => Some(("BG", "Bulgaria")),
        "BH" => Some(("BH", "Bahrain")),
        "BI" => Some(("BI", "Burundi")),
        "BJ" => Some(("BJ", "Benin")),
        "BM" => Some(("BM", "Bermuda")),
        "BN" => Some(("BN", "Brunei")),
        "BO" => Some(("BO", "Bolivia")),
        "BQ" => Some(("BQ", "Caribbean Netherlands")),
        "BR" => Some(("BR", "Brazil")),
        "BS" => Some(("BS", "Bahamas")),
        "BT" => Some(("BT", "Bhutan")),
        "BW" => Some(("BW", "Botswana")),
        "BY" => Some(("BY", "Belarus")),
        "BZ" => Some(("BZ", "Belize")),
        "CA" => Some(("CA", "Canada")),
        "CD" => Some(("CD", "DR Congo")),
        "CF" => Some(("CF", "Central African Republic")),
        "CG" => Some(("CG", "Republic of the Congo")),
        "CH" => Some(("CH", "Switzerland")),
        "CI" => Some(("CI", "Ivory Coast")),
        "CL" => Some(("CL", "Chile")),
        "CM" => Some(("CM", "Cameroon")),
        "CN" => Some(("CN", "China")),
        "CO" => Some(("CO", "Colombia")),
        "CR" => Some(("CR", "Costa Rica")),
        "CU" => Some(("CU", "Cuba")),
        "CV" => Some(("CV", "Cape Verde")),
        "CW" => Some(("CW", "Curacao")),
        "CY" => Some(("CY", "Cyprus")),
        "CZ" => Some(("CZ", "Czech Republic")),
        "DE" => Some(("DE", "Germany")),
        "DJ" => Some(("DJ", "Djibouti")),
        "DK" => Some(("DK", "Denmark")),
        "DM" => Some(("DM", "Dominica")),
        "DO" => Some(("DO", "Dominican Republic")),
        "DZ" => Some(("DZ", "Algeria")),
        "EC" => Some(("EC", "Ecuador")),
        "EE" => Some(("EE", "Estonia")),
        "EG" => Some(("EG", "Egypt")),
        "EH" => Some(("EH", "Western Sahara")),
        "ER" => Some(("ER", "Eritrea")),
        "ES" => Some(("ES", "Spain")),
        "ET" => Some(("ET", "Ethiopia")),
        "FI" => Some(("FI", "Finland")),
        "FJ" => Some(("FJ", "Fiji")),
        "FM" => Some(("FM", "Micronesia")),
        "FO" => Some(("FO", "Faroe Islands")),
        "FR" => Some(("FR", "France")),
        "GA" => Some(("GA", "Gabon")),
        "GB" => Some(("GB", "United Kingdom")),
        "GD" => Some(("GD", "Grenada")),
        "GE" => Some(("GE", "Georgia")),
        "GF" => Some(("GF", "French Guiana")),
        "GG" => Some(("GG", "Guernsey")),
        "GH" => Some(("GH", "Ghana")),
        "GI" => Some(("GI", "Gibraltar")),
        "GL" => Some(("GL", "Greenland")),
        "GM" => Some(("GM", "Gambia")),
        "GN" => Some(("GN", "Guinea")),
        "GP" => Some(("GP", "Guadeloupe")),
        "GQ" => Some(("GQ", "Equatorial Guinea")),
        "GR" => Some(("GR", "Greece")),
        "GT" => Some(("GT", "Guatemala")),
        "GU" => Some(("GU", "Guam")),
        "GW" => Some(("GW", "Guinea-Bissau")),
        "GY" => Some(("GY", "Guyana")),
        "HK" => Some(("HK", "Hong Kong")),
        "HN" => Some(("HN", "Honduras")),
        "HR" => Some(("HR", "Croatia")),
        "HT" => Some(("HT", "Haiti")),
        "HU" => Some(("HU", "Hungary")),
        "ID" => Some(("ID", "Indonesia")),
        "IE" => Some(("IE", "Ireland")),
        "IL" => Some(("IL", "Israel")),
        "IM" => Some(("IM", "Isle of Man")),
        "IN" => Some(("IN", "India")),
        "IQ" => Some(("IQ", "Iraq")),
        "IR" => Some(("IR", "Iran")),
        "IS" => Some(("IS", "Iceland")),
        "IT" => Some(("IT", "Italy")),
        "JE" => Some(("JE", "Jersey")),
        "JM" => Some(("JM", "Jamaica")),
        "JO" => Some(("JO", "Jordan")),
        "JP" => Some(("JP", "Japan")),
        "KE" => Some(("KE", "Kenya")),
        "KG" => Some(("KG", "Kyrgyzstan")),
        "KH" => Some(("KH", "Cambodia")),
        "KM" => Some(("KM", "Comoros")),
        "KN" => Some(("KN", "Saint Kitts and Nevis")),
        "KP" => Some(("KP", "North Korea")),
        "KR" => Some(("KR", "South Korea")),
        "KW" => Some(("KW", "Kuwait")),
        "KY" => Some(("KY", "Cayman Islands")),
        "KZ" => Some(("KZ", "Kazakhstan")),
        "LA" => Some(("LA", "Laos")),
        "LB" => Some(("LB", "Lebanon")),
        "LC" => Some(("LC", "Saint Lucia")),
        "LI" => Some(("LI", "Liechtenstein")),
        "LK" => Some(("LK", "Sri Lanka")),
        "LR" => Some(("LR", "Liberia")),
        "LS" => Some(("LS", "Lesotho")),
        "LT" => Some(("LT", "Lithuania")),
        "LU" => Some(("LU", "Luxembourg")),
        "LV" => Some(("LV", "Latvia")),
        "LY" => Some(("LY", "Libya")),
        "MA" => Some(("MA", "Morocco")),
        "MC" => Some(("MC", "Monaco")),
        "MD" => Some(("MD", "Moldova")),
        "ME" => Some(("ME", "Montenegro")),
        "MF" => Some(("MF", "Saint Martin")),
        "MG" => Some(("MG", "Madagascar")),
        "MK" => Some(("MK", "North Macedonia")),
        "ML" => Some(("ML", "Mali")),
        "MM" => Some(("MM", "Myanmar")),
        "MN" => Some(("MN", "Mongolia")),
        "MO" => Some(("MO", "Macau")),
        "MQ" => Some(("MQ", "Martinique")),
        "MR" => Some(("MR", "Mauritania")),
        "MT" => Some(("MT", "Malta")),
        "MU" => Some(("MU", "Mauritius")),
        "MV" => Some(("MV", "Maldives")),
        "MW" => Some(("MW", "Malawi")),
        "MX" => Some(("MX", "Mexico")),
        "MY" => Some(("MY", "Malaysia")),
        "MZ" => Some(("MZ", "Mozambique")),
        "NA" => Some(("NA", "Namibia")),
        "NC" => Some(("NC", "New Caledonia")),
        "NE" => Some(("NE", "Niger")),
        "NG" => Some(("NG", "Nigeria")),
        "NI" => Some(("NI", "Nicaragua")),
        "NL" => Some(("NL", "Netherlands")),
        "NO" => Some(("NO", "Norway")),
        "NP" => Some(("NP", "Nepal")),
        "NZ" => Some(("NZ", "New Zealand")),
        "OM" => Some(("OM", "Oman")),
        "PA" => Some(("PA", "Panama")),
        "PE" => Some(("PE", "Peru")),
        "PF" => Some(("PF", "French Polynesia")),
        "PG" => Some(("PG", "Papua New Guinea")),
        "PH" => Some(("PH", "Philippines")),
        "PK" => Some(("PK", "Pakistan")),
        "PL" => Some(("PL", "Poland")),
        "PR" => Some(("PR", "Puerto Rico")),
        "PS" => Some(("PS", "Palestine")),
        "PT" => Some(("PT", "Portugal")),
        "PY" => Some(("PY", "Paraguay")),
        "QA" => Some(("QA", "Qatar")),
        "RE" => Some(("RE", "Reunion")),
        "RO" => Some(("RO", "Romania")),
        "RS" => Some(("RS", "Serbia")),
        "RU" => Some(("RU", "Russia")),
        "RW" => Some(("RW", "Rwanda")),
        "SA" => Some(("SA", "Saudi Arabia")),
        "SB" => Some(("SB", "Solomon Islands")),
        "SC" => Some(("SC", "Seychelles")),
        "SD" => Some(("SD", "Sudan")),
        "SE" => Some(("SE", "Sweden")),
        "SG" => Some(("SG", "Singapore")),
        "SI" => Some(("SI", "Slovenia")),
        "SK" => Some(("SK", "Slovakia")),
        "SL" => Some(("SL", "Sierra Leone")),
        "SM" => Some(("SM", "San Marino")),
        "SN" => Some(("SN", "Senegal")),
        "SO" => Some(("SO", "Somalia")),
        "SR" => Some(("SR", "Suriname")),
        "SS" => Some(("SS", "South Sudan")),
        "ST" => Some(("ST", "Sao Tome and Principe")),
        "SV" => Some(("SV", "El Salvador")),
        "SX" => Some(("SX", "Sint Maarten")),
        "SY" => Some(("SY", "Syria")),
        "SZ" => Some(("SZ", "Eswatini")),
        "TC" => Some(("TC", "Turks and Caicos")),
        "TD" => Some(("TD", "Chad")),
        "TG" => Some(("TG", "Togo")),
        "TH" => Some(("TH", "Thailand")),
        "TJ" => Some(("TJ", "Tajikistan")),
        "TL" => Some(("TL", "Timor-Leste")),
        "TM" => Some(("TM", "Turkmenistan")),
        "TN" => Some(("TN", "Tunisia")),
        "TO" => Some(("TO", "Tonga")),
        "TR" => Some(("TR", "Turkey")),
        "TT" => Some(("TT", "Trinidad and Tobago")),
        "TW" => Some(("TW", "Taiwan")),
        "TZ" => Some(("TZ", "Tanzania")),
        "UA" => Some(("UA", "Ukraine")),
        "UG" => Some(("UG", "Uganda")),
        "US" => Some(("US", "United States")),
        "UY" => Some(("UY", "Uruguay")),
        "UZ" => Some(("UZ", "Uzbekistan")),
        "VA" => Some(("VA", "Vatican City")),
        "VC" => Some(("VC", "Saint Vincent")),
        "VE" => Some(("VE", "Venezuela")),
        "VG" => Some(("VG", "British Virgin Islands")),
        "VI" => Some(("VI", "US Virgin Islands")),
        "VN" => Some(("VN", "Vietnam")),
        "VU" => Some(("VU", "Vanuatu")),
        "WS" => Some(("WS", "Samoa")),
        "XK" => Some(("XK", "Kosovo")),
        "YE" => Some(("YE", "Yemen")),
        "YT" => Some(("YT", "Mayotte")),
        "ZA" => Some(("ZA", "South Africa")),
        "ZM" => Some(("ZM", "Zambia")),
        "ZW" => Some(("ZW", "Zimbabwe")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_iptv_m3u_feed_with_groups_and_numbers() {
        let m3u = r#"#EXTM3U
#EXTINF:-1 tvg-id="FujiTV.jp@JOCXDTV" tvg-chno="101" http-referrer="https://mov3.co/" group-title="News;General",World News HD
#EXTVLCOPT:http-user-agent=FluxTest
#EXTVLCOPT:http-referrer=https://mov3.co/
https://live.example.com/news.m3u8
#EXTINF:-1 tvg-id="BBC.uk@HD" tvg-chno="202" group-title="Sports;Entertainment",Arena Sports 4K
/streams/sports.ts|User-Agent=CustomPlayer%2F1.0&Referer=https%3A%2F%2Fsports.example%2F&Origin=https%3A%2F%2Fsports.example
"#;
        let channels = parse_m3u_channels(m3u, Some("https://tv.example.com/feed/list.m3u"))
            .expect("should parse IPTV channels");
        assert_eq!(channels.len(), 2);
        assert_eq!(channels[0].number.as_deref(), Some("101"));
        assert_eq!(channels[0].name, "World News HD");
        assert_eq!(channels[0].categories, vec!["News", "General"]);
        assert_eq!(channels[0].country_code.as_deref(), Some("JP"));
        assert_eq!(channels[0].country, "Japan");
        assert_eq!(channels[0].flag(), "🇯🇵");
        assert_eq!(channels[0].url, "https://live.example.com/news.m3u8");
        assert_eq!(channels[0].user_agent.as_deref(), Some("FluxTest"));
        assert_eq!(channels[0].referrer.as_deref(), Some("https://mov3.co/"));

        assert_eq!(channels[1].number.as_deref(), Some("202"));
        assert_eq!(channels[1].name, "Arena Sports 4K");
        assert_eq!(channels[1].categories, vec!["Sports", "Entertainment"]);
        assert_eq!(channels[1].country_code.as_deref(), Some("GB"));
        assert_eq!(channels[1].country, "United Kingdom");
        assert_eq!(channels[1].flag(), "🇬🇧");
        assert_eq!(channels[1].url, "https://tv.example.com/streams/sports.ts");
        assert_eq!(channels[1].user_agent.as_deref(), Some("CustomPlayer/1.0"));
        assert_eq!(channels[1].referrer.as_deref(), Some("https://sports.example/"));
        assert_eq!(channels[1].origin.as_deref(), Some("https://sports.example"));
    }

    #[test]
    fn skips_hls_master_and_media_manifests() {
        let hls_master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000\n720p.m3u8\n";
        assert!(parse_m3u_channels(hls_master, None).is_none());

        let hls_media = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6.0,\nseg0.ts\n";
        assert!(parse_m3u_channels(hls_media, None).is_none());
    }

    #[test]
    fn parses_pls_playlist_feed() {
        let pls = "[playlist]\nNumberOfEntries=2\nFile1=http://radio.example/ch1\nTitle1=Chill FM\nFile2=http://radio.example/ch2\nTitle2=Jazz HD\n";
        let channels = parse_pls_channels(pls, None).expect("should parse PLS");
        assert_eq!(channels.len(), 2);
        assert_eq!(channels[0].name, "Chill FM");
        assert_eq!(channels[1].name, "Jazz HD");
    }

    #[test]
    fn blocks_unsafe_schemes_and_header_injection_in_remote_playlists() {
        let m3u = r#"#EXTM3U
#EXTINF:-1,Local File Exfil
file:///etc/passwd
#EXTINF:-1,EDL Exploit
edl://%10%secret.mkv
#EXTINF:-1,Device Capture
avdevice://avfoundation:0
#EXTINF:-1 http-origin="https://ok.example/,Cookie: leaked=1",Safe Channel 1
https://live.example.com/one.m3u8|User-Agent=Good%0D%0AX-Bad%3A%201&Referer=file%3A%2F%2F%2Fetc%2Fpasswd
#EXTINF:-1,Safe Channel 2
https://live.example.com/two.m3u8
"#;
        let channels = parse_m3u_channels(m3u, Some("https://untrusted.example/list.m3u"))
            .expect("should keep only safe channels");
        assert_eq!(channels.len(), 2);
        assert_eq!(channels[0].url, "https://live.example.com/one.m3u8");
        assert_eq!(channels[0].origin, None);
        assert_eq!(channels[0].referrer, None);
        assert!(channels[0]
            .user_agent
            .as_deref()
            .is_some_and(|ua| !ua.contains('\r') && !ua.contains('\n')));
        assert_eq!(channels[1].url, "https://live.example.com/two.m3u8");
    }

    #[test]
    fn rewrites_famelack_page_urls() {
        let target = rewrite_famelack_page_url("https://famelack.com/tv/jp/5AwBtXUe7BPXia")
            .expect("should rewrite Japan channel URL");
        assert_eq!(
            target.feed_url,
            "https://raw.githubusercontent.com/famelack/famelack-data/main/tv/countries/jp.json"
        );
        assert_eq!(target.default_title, "Famelack Japan Live TV");
        assert_eq!(target.initial_channel_id.as_deref(), Some("5AwBtXUe7BPXia"));

        let cat = rewrite_famelack_page_url("https://www.famelack.com/tv/categories/news")
            .expect("should rewrite category URL");
        assert_eq!(
            cat.feed_url,
            "https://raw.githubusercontent.com/famelack/famelack-data/main/tv/categories/news.json"
        );
        assert_eq!(cat.initial_channel_id, None);

        assert!(rewrite_famelack_page_url("https://famelack.com@evil.example/tv/jp").is_none());
        assert!(rewrite_famelack_page_url("https://example.com/tv/jp").is_none());
    }

    #[test]
    fn parses_famelack_json_channels_and_filters_unsafe_urls() {
        let json = r#"[
            {
                "nanoid": "5AwBtXUe7BPXia",
                "name": "TBS NEWS DIG",
                "sources": {
                    "youtube": ["https://www.youtube-nocookie.com/embed/Anr15FA9OCI"]
                },
                "languages": ["jpn"],
                "country": "jp",
                "isGeoBlocked": false
            },
            {
                "nanoid": "VFHPY4Y8ToG3zS",
                "name": "Shop Channel",
                "sources": {
                    "streams": ["https://stream3.shopch.jp/HLS/master.m3u8"],
                    "youtube": ["https://www.youtube-nocookie.com/embed/Vq3jz0c7oMs"]
                },
                "country": "jp",
                "isGeoBlocked": true
            },
            {
                "nanoid": "bad0001",
                "name": "Unsafe Channel",
                "sources": {
                    "streams": ["file:///etc/passwd", "edl://exploit"],
                    "youtube": ["https://evil.example/embed/Anr15FA9OCI"]
                },
                "country": "jp",
                "isGeoBlocked": false
            }
        ]"#;
        let channels = parse_famelack_json_channels(
            json,
            Some("https://raw.githubusercontent.com/famelack/famelack-data/main/tv/countries/jp.json"),
        )
        .expect("should parse Famelack JSON");
        assert_eq!(channels.len(), 2);

        assert_eq!(channels[0].name, "TBS NEWS DIG");
        assert_eq!(
            channels[0].url,
            "https://www.youtube.com/watch?v=Anr15FA9OCI"
        );
        assert_eq!(channels[0].tvg_id.as_deref(), Some("5AwBtXUe7BPXia"));
        assert_eq!(channels[0].country_code.as_deref(), Some("JP"));
        assert_eq!(channels[0].country, "Japan");
        assert_eq!(channels[0].flag(), "🇯🇵");
        assert_eq!(channels[0].categories, vec!["YouTube Live"]);

        // Prefers direct HLS stream over YouTube when both are available
        assert_eq!(channels[1].name, "Shop Channel");
        assert_eq!(channels[1].url, "https://stream3.shopch.jp/HLS/master.m3u8");
        assert_eq!(channels[1].categories, vec!["Direct HLS", "Geo-Blocked"]);
    }

    #[test]
    #[ignore = "Requires live network access to GitHub raw and YouTube"]
    fn live_famelack_japan_and_youtube_resolution() {
        let target = rewrite_famelack_page_url("https://famelack.com/tv/jp/5AwBtXUe7BPXia")
            .expect("rewrite Famelack URL");
        let channels = probe_feed_channels("https://famelack.com/tv/jp/5AwBtXUe7BPXia", None, None)
            .expect("probe Famelack JP")
            .expect("should return channels");
        assert!(!channels.is_empty());

        let tbs = channels
            .iter()
            .find(|c| c.tvg_id.as_deref() == target.initial_channel_id.as_deref())
            .expect("should find TBS NEWS DIG by nanoid");
        println!("Found {} channels; matched: {} -> {}", channels.len(), tbs.name, tbs.url);

        let resolved = youtube::resolve_youtube_stream(&tbs.url, None)
            .expect("resolve TBS NEWS DIG live YouTube stream");
        println!(
            "Resolved {} ({:?}) -> {}...",
            tbs.name,
            resolved.quality_label,
            &resolved.playback_url[..resolved.playback_url.len().min(90)]
        );
        assert!(resolved.playback_url.starts_with("https://"));
    }
}
